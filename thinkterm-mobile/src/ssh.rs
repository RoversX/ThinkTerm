//! The network thread: an ssh session to the host, an exec channel running
//! `thinkterm cli --prefer-mux proxy`, and the PDU bytes flowing both ways.
//! Beside it, once a connection, the host desktop's tab icons are read on
//! channels of their own (`icons`).
//!
//! One tokio thread per connection. Bytes to send arrive on an unbounded
//! channel and are written in order; everything that comes back -- data,
//! stderr, the exit status, the close -- is delivered to the core thread
//! through the callback it gave us, which must not block.
//!
//! An unknown host key ends the transport before authentication. The shell
//! asks for explicit approval and retries with that exact fingerprint pinned.
//! A remembered key that changes is always rejected.

use crate::cli::{self, by_name, Cli, Said};
use crate::{addresses, icons};
use crate::performance::network;
use crate::monitor::{SampleKind, Watch, MAX_PROCESS_ROWS};
use anyhow::{anyhow, Context, Result};
use russh::client::{self, Handler};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::ChannelMsg;
use futures::FutureExt;
use std::future::Future;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};
use thinkterm_proto::host::{
    quote_line, says_not_running, system, windows_path, word, System, SYSTEM, UPLOADED, UPLOADS,
};
use thinkterm_quic::diagnostics::failure_kind;
use thinkterm_tab_icons::WireCatalog;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

pub(crate) mod files;

#[derive(Clone)]
pub enum Auth {
    /// An OpenSSH private key file on disk (the probe's throwaway key).
    KeyPath(String),
    /// A private key in OpenSSH or PEM text, with its passphrase if any.
    KeyPem {
        pem: String,
        passphrase: Option<String>,
    },
    Password(String),
}

#[derive(Clone)]
pub struct SshParams {
    pub request_id: String,
    pub host: String,
    pub port: u16,
    /// Other addresses the host answers at, tried after `host`
    /// (`addresses`): each `host` or `host:port`, `port` applying without
    /// one.
    pub other_addresses: Vec<String>,
    pub user: String,
    pub auth: Auth,
    /// The host key fingerprint seen last time (`SHA256:...`), if any.
    pub known_host: Option<String>,
    /// The command to exec; empty means the default proxy invocation.
    pub remote_command: String,
    /// Seconds between keep-alives; 0 sends none.
    pub keepalive_secs: u64,
    /// The host this one is reached through, if any (`ssh -J`).
    pub jump: Option<JumpParams>,
    /// Whether the protocol may move to QUIC where the host's ThinkTerm
    /// offers it (`quic`): the app's setting.
    pub quic: bool,
    /// Whether, with `quic`, a host signed in to through the app's own
    /// tailnet node may move to QUIC through the node too: the app's
    /// setting, off by default.
    pub quic_tailnet: bool,
}

/// A host the connection goes through on its way, as `ssh -J` has it: it
/// is signed in to with its own login, its key held to its own pin, and
/// the session to the host runs end to end through a channel on it. It
/// passes the host's bytes along, encrypted, and sees none of them.
#[derive(Clone)]
pub struct JumpParams {
    pub host: String,
    pub port: u16,
    /// Its other addresses, as `SshParams` has the host's.
    pub other_addresses: Vec<String>,
    pub user: String,
    pub auth: Auth,
    /// Its key's fingerprint seen last time (`SHA256:...`), if any.
    pub known_host: Option<String>,
}

// Connection setup can run alongside a QUIC reconnect. No credentials,
// commands, key fingerprints or host names in a debug dump of either.
impl std::fmt::Debug for Auth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Auth(..)")
    }
}

impl std::fmt::Debug for SshParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshParams")
            .field("quic", &self.quic)
            .field("quic_tailnet", &self.quic_tailnet)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for JumpParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JumpParams").finish_non_exhaustive()
    }
}

/// The queue is ordered. Until a request has been written, progress on
/// earlier writes counts for it too. After that, later writes must not
/// postpone its reply deadline.
#[derive(Clone, Default)]
pub(crate) struct Writes(Arc<Mutex<WriteState>>);

#[derive(Default)]
struct WriteState {
    last: Option<Instant>,
    bulk: Option<BulkWrite>,
}

/// Quinn can accept a whole paste locally before it crosses the wire.
/// Only watch a large transfer while its own reply is outstanding.
struct BulkWrite {
    request: Weak<OnceLock<Instant>>,
    dial: Weak<thinkterm_quic::Dialed>,
    counters: (u64, u64),
    later_writes: u64,
    checked: Instant,
    moved: Instant,
}

impl BulkWrite {
    fn observe(&mut self, now: Instant, counters: (u64, u64)) {
        // Connection counters also see subsequent messages, including
        // replies to mux pings. Those cannot keep a stuck paste alive.
        let frames = counters.0.saturating_sub(self.counters.0);
        if frames > self.later_writes && counters.1 > self.counters.1 {
            self.moved = now;
        }
        self.checked = now;
        self.counters = counters;
        self.later_writes = 0;
    }
}

#[derive(Default)]
pub(crate) struct WriteMark {
    queue: Writes,
    finished: Option<Arc<OnceLock<Instant>>>,
}

impl Writes {
    pub(crate) fn mark(&self, finished: Option<Arc<OnceLock<Instant>>>) -> WriteMark {
        WriteMark { queue: self.clone(), finished }
    }

    pub(crate) fn progress(&self, finished: &Arc<OnceLock<Instant>>) -> Option<Instant> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let last = finished.get().copied().or(state.last);
        if let Some(bulk) = &mut state.bulk {
            if bulk.request.strong_count() == 0 {
                state.bulk = None;
            } else if bulk.request.as_ptr() == Arc::as_ptr(finished) {
                if bulk.checked.elapsed() >= Duration::from_secs(1) {
                    if let Some(dial) = bulk.dial.upgrade() {
                        bulk.observe(Instant::now(), dial.stream_progress());
                    }
                }
                return last.max(Some(bulk.moved));
            }
        }
        last
    }
}

impl WriteMark {
    pub(crate) fn advanced(&self, now: Instant, done: bool) {
        let mut state = self.queue.0.lock().unwrap_or_else(|e| e.into_inner());
        state.last = Some(now);
        if let Some(bulk) = &mut state.bulk {
            if bulk.request.strong_count() == 0 {
                state.bulk = None;
            } else if self.finished.as_ref().is_none_or(|sent| Arc::as_ptr(sent) != bulk.request.as_ptr()) {
                bulk.later_writes += 1;
            }
        }
        if done {
            if let Some(sent) = &self.finished { let _ = sent.set(now); }
        }
    }

    fn watch_bulk(&self, dial: &Arc<thinkterm_quic::Dialed>) {
        let Some(request) = &self.finished else { return };
        let now = Instant::now();
        let bulk = BulkWrite {
            request: Arc::downgrade(request),
            dial: Arc::downgrade(dial),
            counters: dial.stream_progress(),
            later_writes: 0,
            checked: now,
            moved: now,
        };
        self.queue.0.lock().unwrap_or_else(|e| e.into_inner()).bulk = Some(bulk);
    }
}

pub enum Out {
    Bytes(Vec<u8>, WriteMark),
    /// A file of this device's to leave on the host, beside the protocol
    /// (`upload`): read as it is sent, never held whole.
    Upload {
        id: u64,
        name: String,
        path: String,
        draft: bool,
    },
    /// The same into `folder` of the host's, one the files page shows.
    UploadTo {
        id: u64,
        name: String,
        path: String,
        folder: String,
    },
    DiscardDraft { id: u64, file: DraftFile },
    /// Give upload `id` up: what reached the host of it is removed there.
    CancelUpload(u64),
    /// See whether the connection still carries anything (`PROBE_WAIT`):
    /// one that does not is ended at once, rather than when the
    /// keep-alives have gone unanswered long enough.
    Probe,
    /// Open the chat with the agent in `pane`, on a channel of its own
    /// running the host's bridge (`thinkterm cli agent chat`), as opening
    /// `generation`. Ones open before stay open: a chat left is kept a
    /// while, its channel with it, until it is closed (`ChatClose`).
    ChatOpen { pane: u32, generation: u64 },
    /// A line for the bridge of opening `generation`.
    ChatLine { generation: u64, line: String },
    /// Close the channel of opening `generation`.
    ChatClose(u64),
    /// Have the host print what `watch` asks for, on a channel of its own
    /// for the server status page, as `generation`, and again each time it
    /// ends by itself (`monitor`).
    MonitorOpen {
        generation: u64,
        watch: Watch,
    },
    /// Close the server status channel `generation`.
    MonitorClose(u64),
    /// For the files page: a folder, a file, a copy of one (`files`).
    Files(files::Ask),
    Close,
    /// As `Close`, because the server did not answer on it in time
    /// (`Link::shutdown_unanswered`): over QUIC, that counts against QUIC
    /// however much came on it (`quic::Ended::Unanswered`).
    Unanswered,
}

/// Only the local host editor receives the two fingerprints. Diagnostics
/// and reconnect status must not contain either value.
pub struct HostKeyChange {
    pub request_id: String,
    pub expected: String,
    pub fingerprint: String,
    pub jump: bool,
}

impl std::fmt::Debug for HostKeyChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostKeyChange").field("jump", &self.jump).finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub enum Net {
    HostKeyChanged(HostKeyChange),
    /// Transport stopped before authentication; only explicit approval may retry.
    HostKeyRequired {
        request_id: String,
        fingerprint: String,
        /// The key is the jump host's, not the host's own.
        jump: bool,
        /// The other address of the host's that showed the key, as
        /// written, when it was not the host's own (`addresses`).
        address: Option<String>,
    },
    /// Signed in, the proxy running. `via` is the address the connection
    /// went through when it was one of the host's others (`addresses`),
    /// as a person writes it. `quic` is this dial's actual QUIC path,
    /// independent of any SSH session beside it. `windows` where the host is
    /// a Windows computer (`Cli::Named`): ThinkTerm is neither installed nor
    /// updated there from here.
    Connected {
        via: Option<String>,
        quic: Option<crate::quic::Path>,
        windows: bool,
    },
    /// The SSH session beside QUIC signed in to (again), as `via` in
    /// `Connected`: QUIC may connect before it, and it may go another way
    /// after a network change.
    Via(Option<String>),
    Data(Vec<u8>),
    /// SSH accepted more data, on the mux channel or an upload beside it.
    Window { upload: bool },
    Stderr(String),
    Exit(u32),
    /// The host's tab icon cards, read beside the protocol, or why not.
    TabIcons(Result<WireCatalog, String>),
    /// How much of upload `id` has gone, of how much.
    UploadProgress {
        id: u64,
        sent: u64,
        total: u64,
    },
    /// Where upload `id` landed on the host, or why it did not.
    Uploaded {
        id: u64,
        result: Result<String, String>,
        draft: Option<DraftFile>,
    },
    DraftDiscarded { id: u64, removed: bool },
    /// A line from the chat's bridge, under the opening it came from.
    ChatLine { generation: u64, line: String },
    /// The chat's channel ended; `missing` when the host's ThinkTerm has
    /// no bridge (an older one).
    ChatEnded {
        generation: u64,
        missing: bool,
        reason: String,
    },
    /// A server status channel opened (again), the host answering in
    /// `latency_ms`.
    MonitorOpened { generation: u64, latency_ms: u32 },
    /// Whole lines a server status channel printed.
    MonitorLines { generation: u64, lines: Vec<String> },
    /// A server status channel ended other than by itself, or never
    /// opened.
    MonitorEnded { generation: u64, reason: String },
    /// What came of an ask for the files page.
    Files(files::Said),
    Closed(String),
}

struct HostKeyCheck {
    known: Option<String>,
    seen: Arc<Mutex<Option<String>>>,
}

impl Handler for HostKeyCheck {
    type Error = anyhow::Error;
    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool> {
        let fingerprint = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => {
                key.fingerprint(HashAlg::Sha256).to_string()
            }
            PublicKeyOrCertificate::Certificate(cert) => {
                cert.public_key().fingerprint(HashAlg::Sha256).to_string()
            }
        };
        *self.seen.lock().unwrap() = Some(fingerprint.clone());
        match &self.known {
            Some(known) if known != &fingerprint => Err(anyhow!(
                "the host's key changed. Sign-in stopped before authentication"
            )),
            Some(_) => Ok(true),
            None => Err(anyhow!("host key approval required before authentication")),
        }
    }
}

/// Adds `data` to the end of a command's stderr that is kept, `most` bytes of
/// it.
fn keep_end(kept: &mut String, data: &[u8], most: usize) {
    kept.push_str(&String::from_utf8_lossy(data));
    if kept.len() > most {
        let mut cut = kept.len() - most;
        while !kept.is_char_boundary(cut) {
            cut += 1;
        }
        kept.drain(..cut);
    }
}

/// What a command beside the protocol said went wrong: the last line of its
/// stderr. A Windows host's ThinkTerm from before `thinkterm host` says it
/// knows no such thing, over the usage it knows.
fn went_wrong(err: &str) -> Option<String> {
    if err.contains("unrecognized subcommand 'host'") {
        return Some("ThinkTerm on the host is too old for this: update it there".into());
    }
    err.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .next_back()
        .map(str::to_string)
}

/// What the network thread is asked of the chat (`Out::Chat*`).
enum ChatAsk {
    Open { pane: u32, generation: u64 },
    Line { generation: u64, line: String },
    Close(u64),
}

/// The chat's channel: the host's bridge between the phone's chat and the
/// agent in a pane (`thinkterm cli agent chat`), one JSON object a line.
struct Chat {
    /// Which opening of the chat this is: what it says is said under it,
    /// and an opening since makes it old news.
    generation: u64,
    /// SSH accepted the command. Its bridge must still speak; once it
    /// does, a quiet agent (including one waiting for a turn) is normal.
    first_event: Option<tokio::time::Instant>,
    reader: russh::ChannelReadHalf,
    writer: russh::ChannelWriteHalf<client::Msg>,
    lines: ChatLines,
    /// The end of what the command said on stderr, and how it ended.
    err: String,
    exit: Option<u32>,
    /// The session beside QUIC it is on, to end with it (`run_chat`).
    on: Option<Rc<client::Handle<HostKeyCheck>>>,
}

/// Longest line taken from the bridge; a longer one is dropped whole.
const CHAT_LINE: usize = thinkterm_agent_chat::CHAT_LINE_BYTES;
/// Agent initialization and thread discovery precede the first
/// event. Codex alone allows 30 seconds per setup call.
const CHAT_START: Duration = Duration::from_secs(120);
/// Of the bridge's stderr this much of the end is kept: enough for clap's
/// "unrecognized subcommand" over the usage and help lines it prints after.
const CHAT_ERR_KEPT: usize = 4 << 10;

/// History can span hundreds of SSH packets. Scan just the new bytes
/// and give the completed buffer to the core, even for a kept channel.
#[derive(Default)]
struct ChatLines {
    partial: Vec<u8>,
    skipping: bool,
}

impl ChatLines {
    fn feed(&mut self, data: &[u8], mut emit: impl FnMut(String)) {
        for piece in data.split_inclusive(|&byte| byte == b'\n') {
            let end = piece.ends_with(b"\n");
            let bytes = &piece[..piece.len() - usize::from(end)];
            if self.skipping || bytes.len() > CHAT_LINE - self.partial.len() {
                self.partial = Vec::new();
                self.skipping = !end;
                continue;
            }
            self.partial.extend_from_slice(bytes);
            if end {
                let mut line = String::from_utf8(std::mem::take(&mut self.partial))
                    .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
                line.truncate(line.trim_end().len());
                if !line.is_empty() {
                    emit(line);
                }
            }
        }
    }
}

impl Chat {
    async fn open(session: &client::Handle<HostKeyCheck>, command: String, generation: u64) -> Result<Self> {
        let channel = bounded("opening the chat's channel", session.channel_open_session()).await?;
        bounded("starting the chat", channel.exec(true, command)).await?;
        network::note(|s| s.chat_progress(generation, "chat_exec_queued"));
        let (reader, writer) = channel.split();
        Ok(Self {
            generation,
            first_event: Some(tokio::time::Instant::now() + CHAT_START),
            reader,
            writer,
            lines: ChatLines::default(),
            err: String::new(),
            exit: None,
            on: None,
        })
    }

    async fn send(&mut self, line: &str) -> Result<()> {
        let mut bytes = line.as_bytes().to_vec();
        bytes.push(b'\n');
        self.writer.data(&bytes[..]).await.context("writing to the chat")?;
        crate::performance::bytes(|t| &t.chat_tx, bytes.len() as u64);
        Ok(())
    }

    async fn close(self) {
        finish_ssh(async {
            let _ = self.writer.eof().await;
            let _ = self.writer.close().await;
        }).await;
    }

    async fn read(&mut self) -> Result<Option<ChannelMsg>, ()> {
        match self.first_event {
            Some(until) => tokio::select! {
                biased;
                _ = tokio::time::sleep_until(until) => Err(()),
                msg = self.reader.wait() => Ok(msg),
            },
            None => Ok(self.reader.wait().await),
        }
    }

    /// Takes in what the channel said: its lines go on as they end; its
    /// end comes back, to be said once the chat is let go.
    fn take(&mut self, msg: Option<ChannelMsg>, deliver: &dyn Fn(Net)) -> Option<Net> {
        match msg {
            Some(ChannelMsg::Data { data }) => {
                crate::performance::bytes(|t| &t.chat_rx, data.len() as u64);
                self.lines.feed(&data, |line| {
                    if self.first_event.is_some() && serde_json::from_str::<thinkterm_agent_chat::Ev>(&line).is_ok() {
                        self.first_event = None;
                        network::note(|s| s.chat_progress(self.generation, "chat_first_event"));
                    }
                    deliver(Net::ChatLine { generation: self.generation, line });
                });
                None
            }
            Some(ChannelMsg::ExtendedData { data, .. }) => {
                keep_end(&mut self.err, &data, CHAT_ERR_KEPT);
                None
            }
            Some(ChannelMsg::ExitStatus { exit_status }) => {
                self.exit = Some(exit_status);
                None
            }
            Some(ChannelMsg::Close) | None => {
                let (missing, said) = chat_ended(self.exit, &self.err);
                let mut reason = String::from("the chat ended");
                if let Some(code) = self.exit.filter(|c| *c != 0) {
                    reason.push_str(&format!(" with status {code}"));
                }
                if let Some(said) = said {
                    reason.push_str(&format!(": {said}"));
                }
                Some(Net::ChatEnded {
                    generation: self.generation,
                    missing,
                    reason,
                })
            }
            Some(_) => None,
        }
    }
}

/// Whether the bridge was missing (an older ThinkTerm, whose CLI knows no
/// `agent chat`: clap names the subcommand it does not know and exits with
/// 2, which PowerShell on a Windows host hands on as 1; on Windows it knew
/// the word before it had a bridge there), and the line of stderr that says
/// what went wrong: clap's `error:` line, else the last there is.
fn chat_ended(exit: Option<u32>, err: &str) -> (bool, Option<String>) {
    const NO_BRIDGE: [&str; 3] = [
        "unrecognized subcommand",
        "unexpected argument",
        "agent chat is not available on this system",
    ];
    let lines: Vec<&str> = err
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let error = lines
        .iter()
        .find(|l| l.starts_with("error:"))
        .or(lines.last());
    let missing = exit.is_some_and(|code| code != 0)
        && lines
            .iter()
            .any(|l| NO_BRIDGE.iter().any(|said| l.contains(said)));
    (missing, error.map(|l| l.to_string()))
}

/// What runs the chat's bridge for `pane`: the CLI the protocol runs, when
/// it was found; the remote command set by hand, with the chat in place of
/// its proxy, when it is the CLI's proxy (its mux options kept, so the pane
/// is the same mux's); else whatever CLI the login shell finds.
fn chat_command(cli: Option<&Cli>, remote_command: &str, pane: u32) -> String {
    if let Some(cli) = cli {
        return cli.mux(&format!("agent chat --pane {pane}"));
    }
    let set = remote_command.trim();
    if let Some(head) = set.strip_suffix(" proxy") {
        if head.split_whitespace().any(|word| word == "cli") {
            return format!("{head} agent chat --pane {pane}");
        }
    }
    chat_by_login_shell(pane)
}

/// The chat's bridge, run by the login shell from wherever it finds the
/// CLI, the places the probe looks.
fn chat_by_login_shell(pane: u32) -> String {
    let run = format!("exec \"$p\" cli --prefer-mux agent chat --pane {pane}");
    let find = format!(
        "for b in thinkterm wezterm; do p=$(command -v \"$b\" 2>/dev/null) && {run}; done; \
         for p in \"$HOME/.local/bin/thinkterm\" /usr/local/bin/thinkterm /opt/homebrew/bin/thinkterm \
         /Applications/ThinkTerm.app/Contents/MacOS/thinkterm; do [ -x \"$p\" ] && {run}; done; exit 127"
    );
    format!("exec \"${{SHELL:-/bin/sh}}\" -lc '{find}'")
}

/// The next message of any open chat, and which one it is; never while
/// none is open.
async fn chat_wait(chats: &mut [Chat]) -> (usize, Result<Option<ChannelMsg>, ()>) {
    if chats.is_empty() {
        return std::future::pending().await;
    }
    let waits = chats.iter_mut().map(|chat| Box::pin(chat.read()));
    let (msg, at, _) = futures::future::select_all(waits).await;
    (at, msg)
}

/// The chats' channels, run beside the protocol's and polled with it:
/// their openings, writes and closes wait here, never in the loop that
/// reads the protocol, whose reading must not stop (`run`). Several may be
/// open: the one on show, and ones left a while ago, kept to show again
/// at once.
async fn run_chat(
    side: &Side,
    cli: Option<Cli>,
    remote_command: String,
    mut asks: UnboundedReceiver<ChatAsk>,
    deliver: &dyn Fn(Net),
) {
    let mut chats: Vec<Chat> = Vec::new();
    let mut side_now = side.now.clone();
    loop {
        tokio::select! {
            ask = asks.recv() => match ask {
                None => break,
                Some(ChatAsk::Open { pane, generation }) => {
                    let command = chat_command(cli.as_ref(), &remote_command, pane);
                    let opened = match side.session().await {
                        Ok(session) => {
                            let opened = Chat::open(&session, command, generation).await;
                            side.came_to(&session, &opened);
                            opened.map(|chat| Chat { on: Some(session), ..chat })
                        }
                        Err(err) => Err(err),
                    };
                    match opened {
                        Ok(opened) => chats.push(opened),
                        Err(err) => deliver(Net::ChatEnded { generation, missing: false, reason: format!("{err:#}") }),
                    }
                }
                Some(ChatAsk::Line { generation, line }) => {
                    if let Some(at) = chats.iter().position(|chat| chat.generation == generation) {
                        if let Err(err) = chats[at].send(&line).await {
                            chats.remove(at);
                            deliver(Net::ChatEnded { generation, missing: false, reason: format!("{err:#}") });
                        }
                    }
                }
                Some(ChatAsk::Close(generation)) => {
                    if let Some(at) = chats.iter().position(|chat| chat.generation == generation) {
                        chats.remove(at).close().await;
                    }
                }
            },
            (at, msg) = chat_wait(&mut chats) => {
                let Ok(msg) = msg else {
                    let chat = chats.remove(at);
                    deliver(Net::ChatEnded {
                        generation: chat.generation,
                        missing: false,
                        reason: TimedOut("waiting for the chat to start").to_string(),
                    });
                    chat.close().await;
                    continue;
                };
                if let Some(ended) = chats[at].take(msg, deliver) {
                    chats.remove(at);
                    deliver(ended);
                }
            }
            // The session beside QUIC lost: its chats end with it, to open
            // again on the next (`core::chat_ended`). Their channels are
            // let go, not closed: the host may no longer answer.
            Ok(()) = side_now.changed() => {
                let mut at = 0;
                while at < chats.len() {
                    if side.still_on(chats[at].on.as_ref()) {
                        at += 1;
                        continue;
                    }
                    let lost = chats.remove(at);
                    deliver(Net::ChatEnded {
                        generation: lost.generation,
                        missing: false,
                        reason: SIDE_LOST.into(),
                    });
                }
            }
        }
    }
    for chat in chats {
        chat.close().await;
    }
}

/// What the network thread is asked of the server status page's channels
/// (`Out::Monitor*`).
enum MonitorAsk {
    Open { generation: u64, watch: Watch },
    Close(u64),
}

/// Bound the frame before allocating parsed rows or queueing data to the
/// core. Only complete samples (or the script's unsupported reply) cross.
struct MonitorFrame {
    kind: SampleKind,
    partial: Vec<u8>,
    lines: Vec<String>,
    bytes: usize,
    rows: Option<usize>,
    last_sample: Option<tokio::time::Instant>,
}

impl MonitorFrame {
    fn new(kind: SampleKind) -> Self {
        Self { kind, partial: Vec::new(), lines: Vec::new(), bytes: 0, rows: None, last_sample: None }
    }

    fn deadline(&self, started: tokio::time::Instant) -> tokio::time::Instant {
        self.last_sample.unwrap_or(started) + MONITOR_STALL
    }

    fn push(&mut self, data: &[u8], mut deliver: impl FnMut(Vec<String>)) -> Result<(), String> {
        for piece in data.split_inclusive(|b| *b == b'\n') {
            self.bytes += piece.len();
            if self.bytes > MONITOR_SAMPLE_BYTES
                || self.lines.len() >= MONITOR_SAMPLE_LINES
                || self.partial.len() + piece.len() > MONITOR_LINE
            {
                return Err("the host's monitor sample is too large".into());
            }
            self.partial.extend_from_slice(piece);
            if piece.last() != Some(&b'\n') {
                continue;
            }
            let line = String::from_utf8_lossy(&self.partial).trim_end().to_string();
            self.partial.clear();
            let start = match self.kind {
                SampleKind::Stats => line == "@t",
                SampleKind::Processes => line.starts_with("@p "),
            };
            let complete = (line == "@e" && self.rows.is_some()) || line.starts_with("@unsupported ");
            if start {
                self.rows = Some(0);
            } else if !complete && self.kind == SampleKind::Processes {
                if let Some(rows) = &mut self.rows {
                    *rows += 1;
                    if *rows > MAX_PROCESS_ROWS {
                        return Err("the host returned too many monitor process rows".into());
                    }
                }
            }
            self.lines.push(line);
            if complete {
                self.last_sample = Some(tokio::time::Instant::now());
                deliver(std::mem::take(&mut self.lines));
                self.rows = None;
                self.bytes = 0;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod monitor_frame_tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn progress_requires_a_complete_sample_of_the_requested_kind() {
        let mut frame = MonitorFrame::new(SampleKind::Stats);
        let mut samples = Vec::new();
        let opened = tokio::time::Instant::now();
        tokio::time::advance(Duration::from_secs(5)).await;
        for part in [b"banner\n@linux\n".as_slice(), b"@p 0 0\n@e\n", b"@t\n@f /proc/up", b"time\n100 0\n"] {
            frame.push(part, |s| samples.push(s)).unwrap();
            assert!(samples.is_empty());
            assert_eq!(frame.deadline(opened), opened + MONITOR_STALL);
        }
        frame.push(b"@e\n@t\n@e\n", |s| samples.push(s)).unwrap();
        assert_eq!(samples.len(), 2);
        assert!(samples[0].iter().any(|s| s == "@f /proc/uptime"));
        assert_eq!(samples[1], ["@t", "@e"]);
        let next = frame.deadline(opened);
        assert_eq!(next, tokio::time::Instant::now() + MONITOR_STALL);
        tokio::time::advance(MONITOR_STALL).await;
        frame.push(b"@t\n", |_| panic!("incomplete")).unwrap();
        assert!(frame.deadline(opened) <= tokio::time::Instant::now());
    }

    #[test]
    fn the_process_budget_includes_exactly_the_two_top_lists() {
        let row = "123 1.0 8 user example\n";
        let mut frame = MonitorFrame::new(SampleKind::Processes);
        let sample = format!("@p 200 200\n{}", row.repeat(MAX_PROCESS_ROWS));
        frame.push(sample.as_bytes(), |_| panic!("incomplete")).unwrap();
        frame.push(b"@e\n", |s| assert_eq!(s.len(), MAX_PROCESS_ROWS + 2)).unwrap();
        frame.push(sample.as_bytes(), |_| panic!("incomplete")).unwrap();
        assert!(frame.push(row.as_bytes(), |_| panic!("oversized")).is_err());
    }

    #[test]
    fn a_stats_sample_has_a_byte_limit_across_short_lines() {
        let mut frame = MonitorFrame::new(SampleKind::Stats);
        frame.push(b"@t\n", |_| panic!("incomplete")).unwrap();
        let line = format!("{}\n", "x".repeat(1023));
        for _ in 0..(MONITOR_SAMPLE_BYTES / line.len() - 1) {
            frame.push(line.as_bytes(), |_| panic!("incomplete")).unwrap();
        }
        assert!(frame.push(line.as_bytes(), |_| panic!("oversized")).is_err());
    }
}

/// A server status channel: a read-only script that prints what the host
/// is doing a line at a time, and ends by itself after a while
/// (`monitor`).
struct Watched {
    generation: u64,
    watch: Watch,
    reader: russh::ChannelReadHalf,
    writer: russh::ChannelWriteHalf<client::Msg>,
    frame: MonitorFrame,
    err: String,
    exit: Option<u32>,
    started: tokio::time::Instant,
    /// The session beside QUIC it is on, to open again on the next once
    /// that is lost (`run_monitor`).
    on: Option<Rc<client::Handle<HostKeyCheck>>>,
}

/// Allows for the slowest refresh (7 s) and slow host tools.
const MONITOR_STALL: Duration = Duration::from_secs(30);
/// A run that ended by itself sooner than this is not started again: one
/// that keeps ending at once would start for ever.
const MONITOR_RUN_MIN: Duration = Duration::from_secs(20);
/// A sample with an overlong line is rejected before reaching the core.
const MONITOR_LINE: usize = 64 << 10;
// Leave room for per-core counters and mount lists on large hosts.
const MONITOR_SAMPLE_BYTES: usize = 4 << 20;
const MONITOR_SAMPLE_LINES: usize = 32_768;
/// How much of its stderr's end is kept, for the reason it failed.
const MONITOR_ERR_KEPT: usize = 2 << 10;

impl Watched {
    /// Opens its channel and starts it; also how long the host took to
    /// grant the channel, a round trip.
    async fn open(
        session: &client::Handle<HostKeyCheck>,
        generation: u64,
        watch: Watch,
        cli: Option<&Cli>,
    ) -> Result<(Self, u32)> {
        let kind = watch.kind();
        let command = watch.command(cli);
        let asked = std::time::Instant::now();
        let channel = bounded("opening the server status channel", session.channel_open_session()).await?;
        let latency = asked.elapsed().as_millis().min(u32::MAX as u128) as u32;
        bounded("starting the server status", channel.exec(true, command)).await?;
        let (reader, writer) = channel.split();
        let watched = Self {
            generation,
            watch,
            reader,
            writer,
            frame: MonitorFrame::new(kind),
            err: String::new(),
            exit: None,
            started: tokio::time::Instant::now(),
            on: None,
        };
        Ok((watched, latency))
    }

    async fn close(self) {
        let _ = self.writer.eof().await;
        let _ = self.writer.close().await;
    }

    fn deadline(&self) -> tokio::time::Instant {
        self.frame.deadline(self.started)
    }

    /// Takes in what the channel said, its whole lines on to the core; at
    /// its end, whether it ended by itself, and why not.
    fn take(&mut self, msg: Option<ChannelMsg>, deliver: &dyn Fn(Net)) -> Option<Result<(), String>> {
        match msg {
            Some(ChannelMsg::Data { data }) => {
                let result = self.frame.push(&data, |lines| {
                    deliver(Net::MonitorLines { generation: self.generation, lines });
                });
                result.err().map(Err)
            }
            Some(ChannelMsg::ExtendedData { data, .. }) => {
                keep_end(&mut self.err, &data, MONITOR_ERR_KEPT);
                None
            }
            Some(ChannelMsg::ExitStatus { exit_status }) => {
                self.exit = Some(exit_status);
                None
            }
            Some(ChannelMsg::Close) | None => Some(match self.exit {
                Some(0) if self.frame.last_sample.is_some() => Ok(()),
                exit => Err(match (exit, went_wrong(&self.err)) {
                    (_, Some(said)) => said,
                    (Some(code), None) => format!("the host's script ended with status {code}"),
                    (None, None) => "the host ended the server status".to_string(),
                }),
            }),
            Some(_) => None,
        }
    }
}

/// The next message of any server status channel, and which one it is;
/// never while none is open.
async fn monitor_wait(watched: &mut [Watched]) -> (usize, Option<ChannelMsg>) {
    if watched.is_empty() {
        return std::future::pending().await;
    }
    let waits = watched.iter_mut().map(|w| Box::pin(w.reader.wait()));
    let (msg, at, _) = futures::future::select_all(waits).await;
    (at, msg)
}

/// The server status page's channels, run beside the protocol's and
/// polled with it, as the chats' are: every one is read to its end, a
/// channel nobody reads stalling the session's every channel. A run that
/// ends by itself, as each does after about a minute, starts again at
/// once while it is wanted, and so does one whose session beside QUIC was
/// lost; one that fails is said, and left.
async fn run_monitor(
    side: &Side,
    mut asks: UnboundedReceiver<MonitorAsk>,
    deliver: &dyn Fn(Net),
) {
    let mut watched: Vec<Watched> = Vec::new();
    let mut side_now = side.now.clone();
    let open = |generation: u64, watch: Watch| async move {
        let opened = match side.session().await {
            Ok(session) => {
                let opened = async {
                    let cli = side.commands(&session).await?;
                    Watched::open(&session, generation, watch, cli).await
                }.await;
                side.came_to(&session, &opened);
                opened.map(|(watched, latency)| (Watched { on: Some(session), ..watched }, latency))
            }
            Err(err) => Err(err),
        };
        match opened {
            Ok((opened, latency_ms)) => {
                deliver(Net::MonitorOpened { generation, latency_ms });
                Some(opened)
            }
            Err(err) => {
                deliver(Net::MonitorEnded { generation, reason: format!("{err:#}") });
                None
            }
        }
    };
    loop {
        let silent = watched.iter().map(Watched::deadline).min();
        tokio::select! {
            ask = asks.recv() => match ask {
                None => break,
                Some(MonitorAsk::Open { generation, watch }) => {
                    if let Some(at) = watched.iter().position(|w| w.generation == generation) {
                        watched.remove(at).close().await;
                    }
                    if let Some(opened) = open(generation, watch).await {
                        watched.push(opened);
                    }
                }
                Some(MonitorAsk::Close(generation)) => {
                    if let Some(at) = watched.iter().position(|w| w.generation == generation) {
                        watched.remove(at).close().await;
                    }
                }
            },
            (at, msg) = monitor_wait(&mut watched) => {
                if let Some(ended) = watched[at].take(msg, deliver) {
                    let done = watched.remove(at);
                    // Ended with the session under it, not by the host's
                    // script.
                    let lost = done.on.as_ref().is_some_and(|on| on.is_closed()) || !side.still_on(done.on.as_ref());
                    match ended {
                        _ if lost => {
                            if let Some(opened) = open(done.generation, done.watch).await {
                                watched.push(opened);
                            }
                        }
                        Ok(()) if done.started.elapsed() >= MONITOR_RUN_MIN => {
                            if let Some(opened) = open(done.generation, done.watch).await {
                                watched.push(opened);
                            }
                        }
                        Ok(()) => deliver(Net::MonitorEnded {
                            generation: done.generation,
                            reason: "the host's script ended at once".into(),
                        }),
                        Err(reason) => {
                            let generation = done.generation;
                            done.close().await;
                            deliver(Net::MonitorEnded { generation, reason });
                        }
                    }
                }
            }
            () = tokio::time::sleep_until(silent.unwrap_or_else(tokio::time::Instant::now)), if silent.is_some() => {
                let now = tokio::time::Instant::now();
                while let Some(at) = watched.iter().position(|w| w.deadline() <= now) {
                    let quiet = watched.remove(at);
                    let generation = quiet.generation;
                    // Its session may be what went quiet: looked at, and
                    // the page opens again on the next should it be.
                    if let Some(on) = &quiet.on {
                        side.doubt(on);
                    }
                    quiet.close().await;
                    deliver(Net::MonitorEnded { generation, reason: "the host did not finish a monitor sample in time".into() });
                }
            }
            // The session beside QUIC lost: what ran on it opens again on
            // the next. Its channels are let go, not closed: the host may
            // no longer answer.
            Ok(()) = side_now.changed() => {
                let mut lost = Vec::new();
                let mut at = 0;
                while at < watched.len() {
                    if side.still_on(watched[at].on.as_ref()) {
                        at += 1;
                    } else {
                        lost.push(watched.remove(at));
                    }
                }
                for done in lost {
                    if let Some(opened) = open(done.generation, done.watch).await {
                        watched.push(opened);
                    }
                }
            }
        }
    }
    for w in watched {
        w.close().await;
    }
}

/// What the host said to a question.
struct Reply {
    out: String,
    err: String,
    status: Option<u32>,
}

/// How much of what a host says to a question is kept: its end, as an answer
/// comes after whatever a profile printed.
const REPLY_KEPT: usize = 64 << 10;

/// Puts `question` to the host's login shell, on a channel of its own: a
/// profile may print, and on the channel that carries the protocol that
/// would be corruption. A shell that waits, or prints for ever, is ended
/// with its channel.
async fn ask(session: &client::Handle<HostKeyCheck>, question: String) -> Result<Reply> {
    let mut probe = bounded("opening the probe channel", session.channel_open_session()).await?;
    let (mut out, mut err, mut status) = (Vec::new(), String::new(), None);
    let read = async {
        bounded("probing for thinkterm", probe.exec(true, question)).await?;
        loop {
            match tokio::time::timeout(STEP, probe.wait()).await {
                Ok(Some(ChannelMsg::Data { data })) => {
                    out.extend_from_slice(&data);
                    out.drain(..out.len().saturating_sub(REPLY_KEPT));
                }
                Ok(Some(ChannelMsg::ExtendedData { data, .. })) => {
                    keep_end(&mut err, &data, REPLY_KEPT)
                }
                Ok(Some(ChannelMsg::ExitStatus { exit_status })) => status = Some(exit_status),
                Ok(Some(ChannelMsg::Close)) | Ok(None) => return Ok::<(), anyhow::Error>(()),
                Ok(Some(_)) => {}
                Err(_) => anyhow::bail!("probing for thinkterm timed out"),
            }
        }
    };
    // Each message re-arms the step's timeout; this bounds them all.
    let read = match tokio::time::timeout(OUTPUT_DEADLINE, read).await {
        Ok(read) => read,
        Err(_) => Err(anyhow!("probing for thinkterm timed out")),
    };
    if read.is_err() {
        let _ = probe.close().await;
    }
    read.map(|()| Reply {
        out: String::from_utf8_lossy(&out).into_owned(),
        err,
        status,
    })
}

/// That the host has no ThinkTerm, by what it said to a question. The apps
/// offer to install it by these words.
fn no_cli(said: &Reply) -> anyhow::Error {
    let detail = match (said.err.trim().lines().last(), said.status) {
        (Some(line), _) => format!(": {line}"),
        (None, Some(127) | None) => String::new(),
        (None, Some(code)) => format!(" (the shell exited with {code})"),
    };
    anyhow!("no thinkterm on the host{detail}. Install it there, or set the host's remote command")
}

/// How the host's ThinkTerm is run: from the path the login shell finds it
/// at; where that shell cannot read the question (fish, tcsh), from the one
/// `sh` finds; and by its name on a Windows computer, which has no `sh`.
async fn find_cli(session: &client::Handle<HostKeyCheck>) -> Result<Cli> {
    let first = ask(session, cli::ask_login_shell()).await?;
    let mut windows = match cli::said(&first.out) {
        Said::Found(path) => return Ok(Cli::At(path)),
        Said::Missing => return Err(no_cli(&first)),
        Said::Windows => true,
        Said::Nothing => false,
    };
    // Asked together: a shell that is slow to start is waited for once.
    let through_sh = async {
        match windows {
            true => None,
            false => Some(ask(session, cli::ask_sh()).await),
        }
    };
    let (through_sh, named) = tokio::join!(through_sh, ask(session, cli::ASK_BY_NAME.into()));
    // A host that takes one command at a time turned one of them away: it is
    // put again. One with an `sh` that is slow to answer is not taken for a
    // Windows computer, whose shell says at once that it knows none.
    if let Some(said) = through_sh {
        let said = match said {
            Ok(said) => said,
            Err(_) => ask(session, cli::ask_sh()).await?,
        };
        match cli::said(&said.out) {
            Said::Found(path) => return Ok(Cli::At(path)),
            Said::Missing => return Err(no_cli(&said)),
            Said::Windows => windows = true,
            Said::Nothing => {}
        }
    }
    let named = match named {
        Ok(named) => named,
        Err(_) => ask(session, cli::ASK_BY_NAME.into()).await?,
    };
    if cli::names_itself(&named.out) {
        return Ok(Cli::Named);
    }
    // A shell that read the plain command names what it does not know. The
    // apps do not offer to install it: Windows has its own installer.
    anyhow::ensure!(!windows && !named.err.contains("thinkterm"), NO_ANSWER);
    Err(no_cli(&first))
}

/// The longest a command beside the protocol may take, all told.
const OUTPUT_DEADLINE: Duration = Duration::from_secs(60);

/// What `command` prints, on a channel of its own beside the protocol's;
/// more than `limit` bytes is an error. A command that runs on (a forced
/// command in place of the shell, a profile that waits) is ended with its
/// channel.
async fn output(session: &client::Handle<HostKeyCheck>, command: String, limit: usize) -> Result<Vec<u8>> {
    let mut channel = bounded("opening a channel", session.channel_open_session()).await?;
    let mut out = Vec::new();
    let read = async {
        bounded("exec", channel.exec(true, command)).await?;
        loop {
            match tokio::time::timeout(STEP, channel.wait()).await {
                Ok(Some(ChannelMsg::Data { data })) => {
                    out.extend_from_slice(&data);
                    anyhow::ensure!(out.len() <= limit, "more than {limit} bytes");
                }
                Ok(Some(ChannelMsg::Close)) | Ok(None) => return Ok::<(), anyhow::Error>(()),
                Ok(Some(_)) => {}
                Err(_) => anyhow::bail!("no answer"),
            }
        }
    };
    // Each message re-arms the step's timeout; this bounds them all.
    let read = match tokio::time::timeout(OUTPUT_DEADLINE, read).await {
        Ok(read) => read,
        Err(_) => Err(anyhow!("no end in {} s", OUTPUT_DEADLINE.as_secs())),
    };
    if read.is_err() {
        let _ = channel.close().await;
    }
    read.map(|()| out)
}

/// The longest an upload may take, all told: a large file over a slow
/// line. One that hangs is given up by whoever watches its progress.
const UPLOAD_DEADLINE: Duration = Duration::from_secs(6 * 3600);

/// A name for a file on the host: its last component, nothing a shell or
/// a listing would trip on, and never none.
pub fn upload_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = last.chars().filter(|c| !c.is_control()).collect();
    let clean = clean.trim().trim_start_matches('.').to_string();
    match clean.is_empty() {
        true => "file".to_string(),
        false => clean,
    }
}

/// Two drafts containing the same bytes can belong to different messages.
/// Give each its own name, even if a previous upload has been moved away.
/// Keep the random part at the front so host name limits can't truncate it.
fn draft_name(name: &str, windows: bool) -> Result<String> {
    use ring::rand::{SecureRandom, SystemRandom};
    let mut random = [0u8; 16];
    SystemRandom::new()
        .fill(&mut random)
        .map_err(|_| anyhow!("could not generate an attachment name"))?;
    let id = u128::from_be_bytes(random);
    Ok(thinkterm_proto::host::clean_name(&format!("tt-{id:032x}-{name}"), windows))
}

/// A custom proxy command tells us nothing about the login shell. Only a
/// confirmed Unix gets shell scripts. Otherwise use the plain CLI with
/// encoded arguments, including for process searches and tab icons.
async fn by_hand(session: &client::Handle<HostKeyCheck>) -> Result<Option<Cli>> {
    let said = output(session, SYSTEM.into(), UPLOAD_SAID).await?;
    let unix = system(&String::from_utf8_lossy(&said)) == System::Unix;
    Ok((!unix).then_some(Cli::Named))
}

/// Leaves what it reads in the uploads folder under `$1` -- or under
/// that name with ` (1)`, ` (2)`... before its extension where one is
/// there already, the desktop's collision names -- and prints where. It
/// is written beside its place first and moved there only once all `$2`
/// bytes of it have come: an upload given up, or cut off with its
/// connection, leaves nothing behind. The name is claimed by creating it
/// (`set -C`, which fails on one that is there), so two uploads of one
/// name ending together never both take it. `/bin/sh` runs it, whatever
/// the login shell is; a Windows computer's ThinkTerm does the same.
fn upload_command(cli: Option<&Cli>, name: &str, size: u64, draft: bool) -> String {
    if let Some(cli @ Cli::Named) = cli {
        return cli.run(&format!("host upload --name {} --size {size}", word(name)));
    }
    // Drafts can contain private material before the user presses Send.
    // mktemp creates the file with owner-only access, even in a shared
    // uploads folder. Keep the user's umask for regular terminal uploads.
    let temporary = if draft {
        r#"umask 077; t=$(mktemp "$d/.thinkterm-upload.XXXXXXXX") || exit 1"#
    } else {
        r#"t="$d/.thinkterm-upload.$$""#
    };
    format!(
        r#"/bin/sh -c 'd="$HOME/{UPLOADS}"; mkdir -p "$d" || exit 1; n=$1; {temporary}; cat > "$t" || {{ rm -f "$t"; exit 1; }}; if [ "$(wc -c < "$t" | tr -d " ")" != "$2" ]; then rm -f "$t"; exit 1; fi; b=${{n%.*}}; e=${{n##*.}}; if [ "$b" = "$n" ]; then e=; else e=.$e; fi; p="$d/$n"; i=1; while :; do if [ ! -e "$p" ] && [ ! -L "$p" ]; then (set -C; : > "$p") 2>/dev/null && break; [ -e "$p" ] || [ -L "$p" ] || {{ rm -f "$t"; exit 1; }}; fi; p="$d/$b ($i)$e"; i=$((i+1)); done; mv -f "$t" "$p" || {{ rm -f "$t" "$p"; exit 1; }}; printf "\n{UPLOADED}%s\n" "$p"' sh {} {size}"#,
        quote_line(name)
    )
}

/// The same into a folder of the person's choosing. Others may write there
/// too, so nothing goes by a path one of them could turn elsewhere: the file
/// is written in a folder of its own that the shell stays in, and let out
/// under its own name by a hard link, which never takes the place of what is
/// there. If linking fails for any reason other than a collision, stop.
/// A placeholder followed by a rename could overwrite somebody else's file.
fn upload_command_to(folder: &str, name: &str, size: u64) -> Option<String> {
    if !folder.starts_with('/') || name.contains('/') || matches!(name, "" | "." | "..") {
        return None;
    }
    let script = concat!(
        r#"d=${3%/}; [ -d "$d/" ] || { echo missing >&2; exit 1; }; "#,
        r#"cd "$d/" 2>/dev/null && [ -w . ] || { echo denied >&2; exit 1; }; "#,
        r#"q=$(mktemp -d ./.thinkterm-upload.XXXXXXXX) && [ ! -L "$q" ] && cd -P "$q" || { echo "Could not enter a temporary upload folder" >&2; exit 1; }; "#,
        r#"t=; clean() { [ -z "$t" ] || rm -f "$t"; [ .. -ef "$d/" ] && [ . -ef "../$q" ] && rmdir "../$q"; } 2>/dev/null; "#,
        r#"trap clean 0; trap "exit 1" 1 2 15; "#,
        r#"[ -O . ] && [ .. -ef "$d/" ] && [ . -ef "../$q" ] || { echo "Could not verify ownership of the temporary upload folder" >&2; exit 1; }; "#,
        r#"n=$1; set -C; exec 3> "./$n" || exit 1; t=./$n; cat >&3 || exit 1; exec 3>&-; "#,
        r#"[ "$(wc -c < "$t" | tr -d " ")" = "$2" ] || exit 1; "#,
        r#"b=${n%.*}; e=${n##*.}; if [ "$b" = "$n" ]; then e=; else e=.$e; fi; i=1; "#,
        r#"free() { [ ! -e "$1" ] && [ ! -L "$1" ]; }; "#,
        r#"while :; do [ .. -ef "$d/" ] && [ . -ef "../$q" ] || exit 1; "#,
        r#"ln "$t" ../ 2>/dev/null && break; "#,
        r#"if free "../$n"; then echo "Could not create a hard link in this folder" >&2; exit 1; fi; "#,
        r#"n="$b ($i)$e"; i=$((i+1)); free "./$n" && mv "$t" "./$n" || exit 1; t=./$n; done; "#,
        r#"printf "\n%s%s/%s\n" "$4" "$d" "$n""#,
    );
    let folder = thinkterm_proto::host::quote(folder)?;
    Some(format!("/bin/sh -c {} sh {} {size} {folder} {}", quote_line(script), quote_line(name), quote_line(UPLOADED)))
}

/// Takes away a file an upload left there.
fn remove_command(cli: Option<&Cli>, path: &str) -> String {
    match cli {
        Some(cli @ Cli::Named) => cli.run(&format!("host upload-remove {}", word(path))),
        _ => format!("rm -f -- {}", quote_line(path)),
    }
}

/// Only the uploader can issue a receipt. A draft may outlive the SSH
/// channel, and its path may have been reused before the user removes it.
pub(crate) struct DraftFile {
    path: String,
    digest: String,
    windows: bool,
}

impl std::fmt::Debug for DraftFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DraftFile").finish_non_exhaustive()
    }
}

impl DraftFile {
    pub(crate) fn new(path: &str, hash: ring::digest::Context, windows: bool) -> Self {
        use std::fmt::Write;
        let mut digest = String::with_capacity(64);
        for byte in hash.finish().as_ref() {
            write!(digest, "{byte:02x}").unwrap();
        }
        Self {
            path: path.into(),
            digest,
            windows,
        }
    }

    fn command(&self) -> Option<String> {
        if self.windows {
            return Some(Cli::Named.run(&format!(
                "host upload-remove --if-sha256 {} {}",
                self.digest,
                word(&self.path)
            )));
        }
        // Unix hosts include older releases without the host subcommand.
        // Compare the still-open file with the name after hashing. On macOS
        // stat without a path examines stdin. Enter the directory before
        // testing existence so lack of search permission isn't "missing".
        // As in host upload-remove, recheck after moving the entry aside.
        let path = thinkterm_proto::host::quote(&self.path)?;
        let script = concat!(
            r#"p=$1; d="$HOME/$3"; [ "${p%/*}" = "$d" ] && [ ! -L "$d" ] && [ -d "$d" ] && [ -x "$d" ] && cd -P "$d" || exit 1; "#,
            r#"p="./${p##*/}"; [ ! -L "$p" ] || exit 1; "#,
            r#"same() { [ -f "$1" ] && [ ! -L "$1" ] || return 1; "#,
            r#"if [ -d /proc/self/fd ]; then [ "$1" -ef /proc/self/fd/3 ]; "#,
            r#"else opened=$(stat -f "%d:%i" <&3) && named=$(stat -f "%d:%i" "$1") && [ -n "$opened" ] && [ "$opened" = "$named" ]; fi; }; "#,
            r#"if [ -e "$p" ]; then [ -f "$p" ] || exit 1; exec 3< "$p" || exit 1; "#,
            r#"if command -v sha256sum >/dev/null; then h=$(sha256sum <&3) || exit 1; "#,
            r#"else h=$(shasum -a 256 <&3) || exit 1; fi; "#,
            r#"[ "${h%% *}" = "$2" ] && same "$p" || exit 1; "#,
            r#"q=$(mktemp -d ./.thinkterm-discard-XXXXXXXX) || exit 1; f="$q/file"; "#,
            r#"mv "$p" "$f" || { rmdir "$q"; exit 1; }; "#,
            r#"if ! same "$f"; then [ ! -e "$p" ] && [ ! -L "$p" ] && ln "$f" "$p" && rm "$f" && rmdir "$q"; exit 1; fi; "#,
            r#"rm "$f" && rmdir "$q" || exit 1; else [ -x . ] || exit 1; fi; echo thinkterm-discarded"#,
        );
        Some(format!(
            "/bin/sh -c {} sh {path} {} {UPLOADS}",
            quote_line(script),
            self.digest
        ))
    }

    async fn discard(&self, session: &client::Handle<HostKeyCheck>) -> bool {
        let Some(command) = self.command() else { return false };
        output(session, command, UPLOAD_SAID).await.is_ok_and(|out| {
            out.split(|b| *b == b'\n').any(|line| line.trim_ascii() == b"thinkterm-discarded")
        })
    }
}

/// Where the upload's answer says the file is.
fn uploaded_path(out: &[u8]) -> Option<String> {
    String::from_utf8_lossy(out)
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(UPLOADED))
        .filter(|path| path.starts_with('/') || windows_path(path).is_some())
        .map(str::to_string)
}

/// How much of a file goes in one message: small enough that an upload
/// given up stops soon and its progress moves smoothly.
const UPLOAD_CHUNK: usize = 32 * 1024;

/// The most of the host's own words an upload keeps: its answer is the
/// last line, and whatever a login profile prints comes before it.
const UPLOAD_SAID: usize = 64 * 1024;

/// And of the end of what it says went wrong.
const UPLOAD_ERR_KEPT: usize = 4 << 10;

/// How long a connection has to show it still carries anything when asked
/// (`Out::Probe`): long enough for a slow line, short of what a person
/// waits before they kill the app.
const PROBE_WAIT: Duration = Duration::from_secs(5);

/// How long a write is still waited for once the core has let go of its
/// connection: long enough for one that is only slow to go out, its words
/// with it, short of keeping the connection, its session and its
/// channels for as long as the host takes in nothing more.
const LET_GO_WRITE: Duration = Duration::from_secs(2);

/// How often a write's wait looks at whether the core let go.
const LET_GO_LOOK: Duration = Duration::from_millis(100);

/// EOF, close and disconnect go through the same bounded SSH queue as
/// data. Once the writer has finished or given up, a full queue must
/// not keep the old network thread alive just to send its goodbye.
async fn finish_ssh(notify: impl Future) {
    let _ = tokio::time::timeout(Duration::from_secs(1), notify).await;
}

/// Comes `LET_GO_WRITE` after the core let go of the connection -- its
/// last word sent and its sender dropped (`SshLink::let_go`) -- however
/// much of what it asked is still queued. A write waits for the remote's
/// window, which a host that reads nothing more never moves on, and the
/// last word waits behind it.
async fn let_go_of(orders: &UnboundedReceiver<Out>) {
    while !orders.is_closed() {
        tokio::time::sleep(LET_GO_LOOK).await;
    }
    tokio::time::sleep(LET_GO_WRITE).await;
}

/// The core's last word, among what is left of its queue once it let go
/// of the connection: whether that was for want of an answer
/// (`Out::Unanswered`).
fn let_go_unanswered(orders: &mut UnboundedReceiver<Out>) -> bool {
    let mut unanswered = false;
    while let Ok(out) = orders.try_recv() {
        unanswered |= matches!(out, Out::Unanswered);
    }
    unanswered
}

/// A probe's channel is asked for behind whatever the session has queued,
/// and uploads queue a lot: on a slow line its answer comes long after
/// `PROBE_WAIT`. While an upload is under way and the host took more of
/// one in this recently -- counted from the probe's asking, so a phone that
/// slept with the connection dead is not fooled by what moved before --
/// the probe waits on. A host says it took more by widening the upload's
/// window, half the window at a time (a megabyte, for OpenSSH): long
/// enough for the first such step of three uploads started together on a
/// line of a megabit a second, and no longer, for a connection that died.
pub(crate) const UPLOAD_STILL: Duration = Duration::from_secs(30);

/// How many uploads go at once; the rest wait their turn. Each is a
/// channel of the session's, and a host allows only so many (OpenSSH's
/// `MaxSessions` is 10, the terminal's own among them).
pub(crate) const UPLOADS_AT_ONCE: usize = 3;

/// Resolves once `cancel` says the upload was given up; never, if nobody
/// is left to say so.
async fn given_up(cancel: &tokio::sync::watch::Receiver<bool>) {
    let mut cancel = cancel.clone();
    if cancel.wait_for(|given_up| *given_up).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Leave the file at `path` on the host as `name`, on a channel of its
/// own beside the protocol's, and say where it is. It is read as it goes;
/// `progress` hears how much has gone, `took` each time the host says it
/// took more in, and `cancel` set ends it -- at once, wherever the upload
/// is. A completed upload to a chosen folder is final. Only the default
/// uploads folder supports cleanup after the host reports completion.
async fn upload(
    session: &client::Handle<HostKeyCheck>,
    cli: Option<&Cli>,
    name: &str,
    path: &str,
    draft: bool,
    folder: Option<&str>,
    cancel: &tokio::sync::watch::Receiver<bool>,
    progress: &dyn Fn(u64, u64),
    took: &dyn Fn(),
) -> Result<(String, Option<DraftFile>)> {
    use std::io::Read as _;
    let cancelled = || *cancel.borrow();
    let mut file = std::fs::File::open(path).context("opening the file")?;
    let total = file.metadata().context("reading the file's size")?.len();
    let windows = matches!(cli, Some(Cli::Named));
    let mut name = upload_name(name);
    if draft {
        name = draft_name(&name, windows)?;
    }
    let command = match folder {
        None => upload_command(cli, &name, total, draft),
        // A Windows computer's ThinkTerm knows only the uploads folder.
        Some(folder) => upload_command_to(folder, &name, total).filter(|_| !windows).context("no way into that folder")?,
    };
    let channel = bounded("opening a channel", session.channel_open_session()).await?;
    let mut hash = draft.then(|| ring::digest::Context::new(&ring::digest::SHA256));
    let send = async {
        bounded("exec", channel.exec(true, command)).await?;
        // As the protocol's channel: the writer waits for the remote's
        // window, which grows only as the reader takes messages in.
        let (mut reader, writer) = channel.split();
        let mut sent = 0u64;
        let write = async {
            let mut chunk = vec![0u8; UPLOAD_CHUNK];
            progress(0, total);
            loop {
                anyhow::ensure!(!cancelled(), "cancelled");
                let read = file.read(&mut chunk).context("reading the file")?;
                if read == 0 {
                    break;
                }
                // A write may wait long for the host's window on a slow
                // line; giving up does not wait with it.
                tokio::select! {
                    biased;
                    () = given_up(cancel) => anyhow::bail!("cancelled"),
                    written = writer.data(&chunk[..read]) => written.context("writing the file")?,
                }
                crate::performance::bytes(|t| &t.upload_tx, read as u64);
                if let Some(hash) = &mut hash {
                    hash.update(&chunk[..read]);
                }
                sent += read as u64;
                progress(sent, total);
            }
            Ok::<(), anyhow::Error>(())
        };
        // Its end is said whether it went whole or not: the host counts
        // what came and keeps nothing of a file that came short.
        let write = async {
            let written = write.await;
            let _ = writer.eof().await;
            written
        };
        // Once given up, the host has a while to clear away what came and
        // say so; a host that does not is left to its channel's close.
        let gave_up = async {
            given_up(cancel).await;
            tokio::time::sleep(STEP).await;
        };
        let read = async {
            tokio::pin!(gave_up);
            let (mut out, mut err, mut status) = (Vec::new(), String::new(), None);
            loop {
                let msg = tokio::select! {
                    msg = reader.wait() => msg,
                    () = &mut gave_up => break,
                };
                match msg {
                    Some(ChannelMsg::Data { data }) => {
                        // Read to the end whatever comes: a channel nobody
                        // reads fills, and a full one stalls the session's
                        // every channel, the terminal's too. Only the last
                        // of it is kept; the answer is its last line.
                        out.extend_from_slice(&data);
                        if out.len() > UPLOAD_SAID {
                            out.drain(..out.len() - UPLOAD_SAID);
                        }
                    }
                    Some(ChannelMsg::ExtendedData { data, .. }) => {
                        keep_end(&mut err, &data, UPLOAD_ERR_KEPT)
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => status = Some(exit_status),
                    // The host took more of the file in: the connection
                    // carries, however slowly.
                    Some(ChannelMsg::WindowAdjusted { .. }) => took(),
                    Some(ChannelMsg::Close) | None => break,
                    Some(_) => {}
                }
            }
            match uploaded_path(&out) {
                Some(path) if status.unwrap_or(0) == 0 => Ok(path),
                _ => Err(anyhow!(
                    went_wrong(&err).unwrap_or_else(|| "the host did not take the file".into())
                )),
            }
        };
        // A host that rejects the command may close the channel without
        // ever granting the writer more window. Stop writing on rejection.
        // Success still requires a complete write and the host's reply.
        let (written, read) = {
            tokio::pin!(write, read);
            tokio::select! {
                biased;
                written = &mut write => (written, read.await),
                reply = &mut read => {
                    let written = if reply.is_ok() { write.await } else { Ok(()) };
                    (written, reply)
                }
            }
        };
        // A host reply naming some other upload cannot authorize deletion,
        // even if we were cancelled while waiting for it.
        let receipt = match (hash, &read) {
            (Some(hash), Ok(landed)) => {
                let leaf = landed.rsplit(['/', '\\']).next().unwrap_or_default();
                anyhow::ensure!(leaf == name, "the host returned a different attachment name");
                Some(DraftFile::new(landed, hash, windows))
            }
            _ => None,
        };
        if cancelled() {
            let _ = writer.close().await;
            if folder.is_some() {
                // The host may have finished before Cancel arrived. We do
                // not own whatever now occupies that path in a shared folder.
                return match read {
                    Ok(path) if sent == total => Ok((path, None)),
                    _ => Err(anyhow!("cancelled")),
                };
            }
            // Given up after the last of it went: the host may have put
            // the file in its place already, and it is taken away again.
            if let Some(file) = receipt {
                anyhow::ensure!(file.discard(session).await, "draft cleanup failed");
            } else if draft && sent == total {
                // All bytes went out, but there is no confirmed path to check.
                anyhow::bail!("draft cleanup unconfirmed");
            } else if !draft {
                if let Ok(landed) = &read {
                    let _ = output(session, remove_command(cli, landed), UPLOAD_SAID).await;
                }
            }
            anyhow::bail!("cancelled");
        }
        // Why the sending stopped is the reason, before what the host
        // made of a file that came short.
        match (written, read) {
            (Err(err), _) => Err(err),
            (Ok(()), read) => read.map(|path| (path, receipt)),
        }
    };
    match tokio::time::timeout(UPLOAD_DEADLINE, send).await {
        Ok(sent) => sent,
        Err(_) => Err(anyhow!("no end in {} s", UPLOAD_DEADLINE.as_secs())),
    }
}

/// The host desktop's tab icon cards, as its server gives a page them
/// (`icons`): its settings, then the glyphs it imported that they name.
async fn tab_icons(
    session: &client::Handle<HostKeyCheck>,
    cli: Option<&Cli>,
) -> Result<WireCatalog> {
    // Room for what a login profile prints before the file.
    let out = output(
        session,
        icons::settings_command(cli),
        icons::SETTINGS_LIMIT + 64 * 1024,
    )
    .await?;
    let cards = icons::desktop_cards(&out).ok_or_else(|| anyhow!("no answer from the host"))?;
    let mut svgs = std::collections::HashMap::new();
    for hashes in icons::imported(&cards).chunks(icons::SVGS_AT_ONCE) {
        // Glyphs that cannot be read are left out and the cards kept, as
        // the host's server sends them to a page.
        let Ok(out) = output(
            session,
            icons::svgs_command(cli, hashes),
            icons::svgs_limit(hashes.len()),
        )
        .await
        else {
            break;
        };
        svgs.extend(icons::imported_svgs(&out, hashes));
    }
    Ok(cards.wire(|hash| svgs.get(hash).cloned()))
}

/// Start the connection on its own thread. Returns the sender for bytes
/// to write; dropping it (or sending `Out::Close`) ends the session.
pub fn spawn(params: SshParams, deliver: Box<dyn Fn(Net) + Send>) -> UnboundedSender<Out> {
    let (out_tx, out_rx) = unbounded_channel();
    let binding = network::begin_dial();
    std::thread::Builder::new()
        .name("thinkterm-net".into())
        .spawn(move || {
            if let Some(binding) = binding { network::bind(binding); }
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    deliver(Net::Closed(format!("tokio runtime: {err}")));
                    return;
                }
            };
            let outcome = runtime.block_on(run(params, out_rx, &deliver));
            let reason = match outcome {
                Ok(reason) => reason,
                Err(err) => format!("{err:#}"),
            };
            deliver(Net::Closed(reason));
        })
        .expect("spawning the network thread");
    out_tx
}

/// Install ThinkTerm on the host, or bring its own to the app's release
/// (`install`), on a session of its own, on a thread of its own, as the
/// desktop opens one for it: what the job says goes to `tell`, the
/// person's answers come through the sender returned. Dropping it ends
/// the job where it may still be stopped.
pub fn spawn_install(
    params: SshParams,
    job: crate::install::Job,
    tell: Box<dyn Fn(crate::install::Event) + Send>,
) -> UnboundedSender<crate::install::Reply> {
    let (reply_tx, mut replies) = unbounded_channel();
    std::thread::Builder::new()
        .name("thinkterm-install".into())
        .spawn(move || {
            let done = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(runtime) => runtime.block_on(async {
                    // A key to approve, or any other question of the
                    // connection's, ends it: the host was reached before.
                    let connect = async { signed_in(&params, &|_: Net| {}).await.map(Remote) };
                    crate::install::run(job, &crate::install::Https, connect, &mut replies, &*tell).await
                }),
                Err(err) => {
                    tell(crate::install::Event::Line(format!("tokio runtime: {err}")));
                    crate::install::Done::Failed(crate::install::Why::Error)
                }
            };
            tell(crate::install::Event::Done(done));
        })
        .expect("spawning the install thread");
    reply_tx
}

/// The host, signed in to, for the install's commands.
struct Remote(SignedIn);

/// The longest the host's installer may say nothing: it prints its
/// download's progress every two seconds, and unpacking is quick.
const INSTALL_QUIET: Duration = Duration::from_secs(10 * 60);

/// After the exit status, the rest of the output is waited for this long.
const AFTER_EXIT: Duration = Duration::from_secs(5);

/// A line of the host's longer than this is given in pieces.
const INSTALL_LINE: usize = 16 * 1024;

/// The whole lines in `pending`, each without its newline, given to
/// `line`; a line too long for `INSTALL_LINE` in pieces. What is left is
/// the start of the next.
fn take_lines(pending: &mut Vec<u8>, line: &mut dyn FnMut(String)) {
    while let Some(end) = pending
        .iter()
        .take(INSTALL_LINE)
        .position(|&b| b == b'\n')
        .or((pending.len() >= INSTALL_LINE).then_some(INSTALL_LINE - 1))
    {
        let rest = pending.split_off(end + 1);
        let whole = pending.strip_suffix(b"\n").unwrap_or(pending);
        line(String::from_utf8_lossy(whole).into_owned());
        *pending = rest;
    }
}

impl crate::install::Host for Remote {
    async fn capture(&self, command: &str) -> Result<String> {
        let out = output(&self.0.session, command.to_string(), 64 << 10).await?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    async fn relay(&self, command: &str, input: Vec<u8>, line: &mut dyn FnMut(String)) -> Result<Option<u32>> {
        let channel = bounded("opening a channel", self.0.session.channel_open_session()).await?;
        bounded("exec", channel.exec(true, command)).await?;
        let (mut reader, writer) = channel.split();
        // The input goes while the output is read; it stays open until the
        // command has ended, which reads it by exact lengths.
        let send = async {
            if !input.is_empty() {
                writer.data(&input[..]).await.context("sending the installer over SSH")?;
            }
            Ok::<(), anyhow::Error>(())
        };
        let read = async {
            let (mut out, mut err, mut status) = (Vec::new(), Vec::new(), None);
            loop {
                let wait = if status.is_some() { AFTER_EXIT } else { INSTALL_QUIET };
                match tokio::time::timeout(wait, reader.wait()).await {
                    Ok(Some(ChannelMsg::Data { data })) => {
                        out.extend_from_slice(&data);
                        take_lines(&mut out, line);
                    }
                    Ok(Some(ChannelMsg::ExtendedData { data, .. })) => {
                        err.extend_from_slice(&data);
                        take_lines(&mut err, line);
                    }
                    Ok(Some(ChannelMsg::ExitStatus { exit_status })) => status = Some(exit_status),
                    Ok(Some(ChannelMsg::Close)) | Ok(None) => break,
                    Ok(Some(_)) => {}
                    Err(_) if status.is_some() => break,
                    Err(_) => anyhow::bail!("the host said nothing for {} minutes", INSTALL_QUIET.as_secs() / 60),
                }
            }
            for rest in [out, err] {
                if !rest.is_empty() {
                    line(String::from_utf8_lossy(&rest).into_owned());
                }
            }
            Ok(status)
        };
        // Done once the reading is: input the command never took leaves the
        // sending parked on a window that does not open again (it stopped
        // reading, or the link died), and nothing else wakes it.
        let (sent, read) = {
            tokio::pin!(send, read);
            let mut sent = None;
            loop {
                tokio::select! {
                    result = &mut send, if sent.is_none() => sent = Some(result),
                    result = &mut read => break (sent, result),
                }
            }
        };
        let _ = writer.close().await;
        // Ended with a status, that is what it says, all of its input taken
        // in or not: a command that stops early (a host it does not run on)
        // reads no more, and the input's failing to go is no news.
        match read? {
            Some(status) => Ok(Some(status)),
            None => match sent {
                Some(sent) => sent.map(|()| None),
                None => Err(anyhow!("the host stopped taking the installer")),
            },
        }
    }
}

/// How long any one step of the handshake may take. The transport's
/// own keepalive only starts once the login is through, so until then
/// this is the only thing that ends a server that stops answering.
const STEP: Duration = Duration::from_secs(15);

async fn bounded<T, E>(
    what: &'static str,
    fut: impl std::future::Future<Output = std::result::Result<T, E>>,
) -> Result<T>
where
    E: std::error::Error + Send + Sync + 'static,
{
    match tokio::time::timeout(STEP, fut).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(err)) => Err(anyhow::Error::new(err).context(what)),
        Err(_) => Err(anyhow::Error::new(TimedOut(what))),
    }
}

/// A step of a session's (`bounded`) the host did not answer in time.
#[derive(Debug)]
struct TimedOut(&'static str);

impl std::fmt::Display for TimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} timed out", self.0)
    }
}

impl std::error::Error for TimedOut {}

/// Whether what failed was a step the host did not answer in time.
fn timed_out(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| cause.is::<TimedOut>())
}

/// A legacy editor could leave an imported private key in a password
/// field. Do not send it even if that record predates separate drafts.
fn check_password(value: &str) -> Result<()> {
    let header = value.trim_start().lines().next().unwrap_or_default();
    anyhow::ensure!(
        !(header.starts_with("-----BEGIN ") && header.ends_with("PRIVATE KEY-----")),
        "an SSH key cannot be used as a password. Edit this login before reconnecting"
    );
    Ok(())
}

/// Sign in to a session's host as `user`. `who` names that host in what
/// goes wrong, so a jump host's key or password that fails is not taken
/// for the host's behind it; `host` and `port` are its address as saved,
/// for the security key's sheet to name it.
async fn sign_in(
    session: &mut client::Handle<HostKeyCheck>,
    user: &str,
    auth: &Auth,
    who: &str,
    (host, port): (&str, u16),
) -> Result<()> {
    let target = || crate::security_key::SecurityKeyTarget {
        host: host.to_string(),
        port,
        user: user.to_string(),
    };
    let auth = async {
        // A security key's file, opened once, and off this thread: under a
        // passphrase that is bcrypt's work, seconds of it at many rounds.
        let mut security_key = match auth {
            Auth::KeyPem { pem, passphrase } => {
                let (pem, passphrase) = (pem.clone(), passphrase.clone());
                tokio::task::spawn_blocking(move || {
                    crate::security_key::read(&pem, passphrase.as_deref())
                })
                .await
                .context("opening the key file")?
            }
            _ => None,
        };
        anyhow::Ok(match auth {
            Auth::KeyPath(path) if read_security_key(path).is_some() => {
                let key = read_security_key(path).expect("just read");
                security_key_auth(session, user, key, target()).await?
            }
            Auth::KeyPem { .. } if security_key.is_some() => {
                let key = security_key.take().expect("just read")?;
                security_key_auth(session, user, key, target()).await?
            }
            Auth::KeyPath(path) => {
                let key = russh::keys::load_secret_key(path, None).with_context(|| format!("loading the key {path}"))?;
                bounded(
                    "publickey auth",
                    session.authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), None)),
                )
                .await?
            }
            Auth::KeyPem { pem, passphrase } => {
                let key = russh::keys::decode_secret_key(pem, passphrase.as_deref()).context("reading the private key")?;
                bounded(
                    "publickey auth",
                    session.authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), None)),
                )
                .await?
            }
            Auth::Password(password) => {
                check_password(password)?;
                bounded("password auth", session.authenticate_password(user, password.as_str())).await?
            }
        })
    }
    .await;
    // The session gone under the sign-in says nothing of the login or the
    // key: the network went, and signing in again may well work. A host
    // that turns the login down says so first, and names what else it
    // takes; russh answers a session that ended with a failure naming
    // nothing.
    let gone = session.is_closed()
        && match &auth {
            Err(_) => true,
            Ok(client::AuthResult::Failure { remaining_methods, .. }) => remaining_methods.is_empty(),
            Ok(client::AuthResult::Success) => false,
        };
    if gone {
        anyhow::bail!("the connection to {who} closed while signing in");
    }
    let auth = auth.with_context(|| format!("signing in to {who}"))?;
    if !auth.success() {
        anyhow::bail!("{who} refused the login for {user}");
    }
    Ok(())
}

/// The security key credential in the key file at `path`, if it is one.
fn read_security_key(path: &str) -> Option<thinkterm_security_key::SkKey> {
    std::fs::read_to_string(path).ok().and_then(|text| crate::security_key::parse(&text))
}

/// Sign in with a security key's credential: the key signs on the phone's
/// side, through the shell, held to it or plugged in. Not held to `STEP`:
/// the person may first have to find the key.
async fn security_key_auth(
    session: &mut client::Handle<HostKeyCheck>,
    user: &str,
    key: thinkterm_security_key::SkKey,
    target: crate::security_key::SecurityKeyTarget,
) -> Result<client::AuthResult> {
    let public = russh::keys::ssh_key::PublicKey::from_bytes(&key.public_blob())
        .context("reading the security key's public key")?;
    let mut signer = crate::security_key::SkSigner {
        key_name: key.comment.clone(),
        key,
        target,
    };
    match tokio::time::timeout(
        Duration::from_secs(180),
        session.authenticate_publickey_with(user, public, None, &mut signer),
    )
    .await
    {
        Ok(Ok(result)) => Ok(result),
        Ok(Err(err)) => Err(anyhow!("security key auth: {err}")),
        Err(_) => Err(anyhow!("security key auth timed out")),
    }
}

/// A stream to a host, however it was reached: the system's network, the
/// tailnet's node, or a channel through a jump host.
trait Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> Io for T {}
type Stream = Box<dyn Io>;

/// A TCP connection to `host:port` over the system's network.
async fn tcp(host: &str, port: u16) -> Result<tokio::net::TcpStream> {
    match tokio::time::timeout(STEP, tokio::net::TcpStream::connect((host, port))).await {
        Ok(Ok(stream)) => {
            // Keystrokes, and the screen updates that answer them, are
            // small writes: each goes out at once instead of waiting for the
            // one before it to be acknowledged (Nagle's algorithm).
            if let Err(err) = stream.set_nodelay(true) {
                log::warn!("SSH: could not set TCP_NODELAY: {}", err.kind());
            }
            Ok(stream)
        }
        Ok(Err(err)) => Err(err.into()),
        Err(_) => Err(anyhow!("connecting timed out")),
    }
}

/// What reaching one address gave: the stream; how much of the
/// handshake's `STEP` its connecting took, which a TCP connection shares
/// with the handshake as one dial (a tailnet's or a jump host's way has
/// bounds of its own); and what else the caller wants back.
type Reached<T> = (Stream, Duration, T);

/// The ssh transport to a host known as `own`, at the first of
/// `candidates` that answers (`addresses::race`; `one_at_a_time` through
/// a jump host), `reach` making each one's connection; the key it shows is
/// held to `known` and left in `seen`.
///
/// An address where the handshake goes wrong is passed over and the rest
/// are raced again, unless the key is the trouble: one to approve, or a
/// pinned one that changed at the host's own address, is the person's to
/// hear of. At an other address a key other than the pinned one is some
/// other machine's, and passed over too.
///
/// Gives back the handshake's outcome, the address it went through and
/// what `reach` gave beside the stream; an error when no address answered.
async fn transport<T, F, Fut>(
    config: &Arc<client::Config>,
    own: &(String, u16),
    mut candidates: Vec<(String, u16)>,
    one_at_a_time: bool,
    known: &Option<String>,
    seen: &Arc<Mutex<Option<String>>>,
    reach: F,
) -> Result<(Result<client::Handle<HostKeyCheck>>, (String, u16), T)>
where
    F: Fn(String, u16) -> Fut,
    Fut: Future<Output = Result<Reached<T>>>,
{
    let several = candidates.len() > 1;
    let stagger = (!one_at_a_time).then_some(addresses::STAGGER);
    let mut failures = Vec::new();
    let none_answered = |failures: &[String]| anyhow!("none of the host's addresses answered: {}", failures.join("; "));
    loop {
        let raced = addresses::race(&candidates, stagger, |host, port| reach(host.to_string(), port)).await;
        let ((stream, spent, beside), index, lost) = match raced {
            Ok(won) => won,
            Err(mut lost) if !several && lost.len() == 1 => return Err(lost.remove(0).1),
            Err(lost) => {
                failures.extend(lost.into_iter().map(|(index, err)| {
                    format!("{}: {err:#}", addresses::shown(&candidates[index], own.1))
                }));
                return Err(none_answered(&failures));
            }
        };
        let address = candidates[index].clone();
        *seen.lock().unwrap() = None;
        let handler = HostKeyCheck {
            known: known.clone(),
            seen: Arc::clone(seen),
        };
        let handshake = tokio::time::timeout(
            STEP.saturating_sub(spent),
            client::connect_stream(Arc::clone(config), stream, handler),
        )
        .await;
        let shown = seen.lock().unwrap().clone();
        let to_approve = known.is_none() && shown.is_some();
        let changed = matches!((known, &shown), (Some(known), Some(shown)) if known != shown);
        let why = match &handshake {
            Ok(Ok(_)) => None,
            // Said without the words of a key that changed: the host's own
            // may still answer another time.
            Ok(Err(_)) if changed && address != *own => Some("some other machine answers there".to_string()),
            Ok(Err(_)) if to_approve || changed => None,
            Ok(Err(err)) => Some(format!("{err:#}")),
            Err(_) => Some("connecting timed out".to_string()),
        };
        let Some(why) = why else {
            let dial = handshake.expect("a handshake that ended");
            return Ok((dial, address, beside));
        };
        if !several {
            // The host's only address fails as it always has.
            let dial = handshake.context("connecting timed out")?;
            return Ok((dial, address, beside));
        }
        // Those that failed before it are not tried again either: only the
        // ones cut short when it won, and the ones not started yet.
        failures.extend(lost.iter().map(|(at, err)| format!("{}: {err:#}", addresses::shown(&candidates[*at], own.1))));
        failures.push(format!("{}: {why}", addresses::shown(&address, own.1)));
        let gone: Vec<usize> = lost.iter().map(|(at, _)| *at).chain([index]).collect();
        candidates = candidates
            .into_iter()
            .enumerate()
            .filter(|(at, _)| !gone.contains(at))
            .map(|(_, candidate)| candidate)
            .collect();
        if candidates.is_empty() {
            return Err(none_answered(&failures));
        }
    }
}

/// Report a jump host's key only when no other route worked. A later
/// address might reach the target over the tailnet without this jump.
struct JumpKeyAsked {
    fingerprint: String,
    expected: Option<String>,
    /// The jump host's other address that showed it, if not its own.
    address: Option<String>,
}

impl std::fmt::Debug for JumpKeyAsked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}

impl std::fmt::Display for JumpKeyAsked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.expected.is_some() {
            "the jump host's ssh transport: the host's key changed. Sign-in stopped before authentication"
        } else {
            "the jump host's ssh transport: host key approval required before authentication"
        })
    }
}

impl std::error::Error for JumpKeyAsked {}

/// The session to the jump host, signed in. It is reached as any host is,
/// at whichever of its addresses answers first, over the tailnet's node
/// when that is one of its machines, and held to the key pinned for it:
/// one not pinned yet fails it with `JumpKeyAsked`, before any of its
/// credentials go.
async fn sign_in_to_jump(jump: &JumpParams, config: &Arc<client::Config>) -> Result<client::Handle<HostKeyCheck>> {
    let seen = Arc::new(Mutex::new(None));
    let own = (jump.host.clone(), jump.port);
    let candidates = addresses::candidates(&jump.host, jump.port, "", &jump.other_addresses);
    let several = candidates.len() > 1;
    let reach = |host: String, port: u16| async move {
        match crate::tailnet::dial(&host, port).await {
            Some(Ok((stream, _))) => Ok((Box::new(stream) as Stream, Duration::ZERO, ())),
            Some(Err(err)) => Err(err.context("reaching the jump host through the tailnet")),
            None => {
                let began = std::time::Instant::now();
                let stream = tcp(&host, port).await.map_err(|err| crate::tailnet::system_failed(&host, err))?;
                Ok((Box::new(stream) as Stream, began.elapsed(), ()))
            }
        }
    };
    let (dial, address, ()) = match transport(config, &own, candidates, false, &jump.known_host, &seen, reach).await {
        Ok(reached) => reached,
        Err(err) => {
            if several {
                addresses::forget_reached(&own.0, own.1, "");
            }
            return Err(err.context("connecting to the jump host"));
        }
    };
    if dial.is_err() {
        if let Some(fingerprint) = seen.lock().unwrap().clone().filter(|key| {
            jump.known_host.is_none() || (address == own && jump.known_host.as_ref() != Some(key))
        }) {
            return Err(JumpKeyAsked {
                fingerprint,
                expected: jump.known_host.clone(),
                address: (address != own).then(|| addresses::shown(&address, own.1)),
            }
            .into());
        }
    }
    let mut session = dial.context("the jump host's ssh transport")?;
    sign_in(&mut session, &jump.user, &jump.auth, "the jump host", (&jump.host, jump.port)).await?;
    if several {
        addresses::remember_reached(&own.0, own.1, "", &address);
    }
    Ok(session)
}

/// How a session reached its host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    /// Over the phone's own network.
    System,
    /// Through the app's own tailnet node, the one taken when `nodes_gone`
    /// of them had gone (`tailnet::dial`).
    Tailnet { nodes_gone: u64 },
    /// Through a channel on the jump host's session.
    Jump,
}

impl Way {
    fn label(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Tailnet { .. } => "tailnet",
            Self::Jump => "jump",
        }
    }
}

/// Whether a session that reached its host `way` went where QUIC goes by
/// `path`: over the phone's own network, or through the app's own node.
fn same_way(path: &crate::quic::Path, way: Way) -> bool {
    matches!(
        (path, way),
        (crate::quic::Path::System, Way::System) | (crate::quic::Path::Tailnet { .. }, Way::Tailnet { .. })
    )
}

/// A session signed in to the host, and what it took to reach it.
struct SignedIn {
    session: client::Handle<HostKeyCheck>,
    /// The jump host's session it runs through, held as long as it.
    _through: Option<Arc<client::Handle<HostKeyCheck>>>,
    /// The other address of the host's it went through, as a person
    /// writes it (`addresses`).
    via: Option<String>,
    way: Way,
    /// The name or address of the host's that got through: through the
    /// app's own node, the one the node has the machine by.
    reached: String,
}

/// Reach the host and sign in, as every connection to it is made: through
/// the app's tailnet, its jump host or the system's network, each of its
/// addresses raced, its key held to the one seen before.
async fn signed_in(params: &SshParams, deliver: &dyn Fn(Net)) -> Result<SignedIn> {
    let config = Arc::new(client::Config {
        inactivity_timeout: None,
        keepalive_interval: (params.keepalive_secs > 0).then(|| Duration::from_secs(params.keepalive_secs)),
        keepalive_max: 3,
        ..Default::default()
    });
    let seen = Arc::new(Mutex::new(None));
    // A machine of the tailnet the app has joined is reached through the
    // app's own node, and never through a jump host, as on the desktop;
    // every other host by the system's network, or through its jump host.
    // That one is signed in to once, when an address first needs it, and
    // held on to while the session through it lasts.
    let jump_login = params.jump.as_ref().map(|jump| {
        let config = &config;
        async move {
            sign_in_to_jump(jump, config)
                .await
                .map(Arc::new)
                .map_err(Arc::new)
        }
        .shared()
    });
    let reach = |host: String, port: u16| {
        let jump_login = jump_login.clone();
        async move {
            match crate::tailnet::dial(&host, port).await {
                Some(Ok((stream, nodes_gone))) => {
                    return Ok((Box::new(stream) as Stream, Duration::ZERO, Way::Tailnet { nodes_gone }))
                }
                Some(Err(err)) => return Err(err.context("reaching the machine through the tailnet")),
                None => {}
            }
            match jump_login {
                Some(login) => {
                    let session = login.await.map_err(|err| anyhow!("{err:#}"))?;
                    // The jump host connects to the host as it names it: an
                    // address only its own network knows is found there.
                    let tunnel = bounded(
                        "opening the way through the jump host",
                        session.channel_open_direct_tcpip(host.as_str(), u32::from(port), "127.0.0.1", 0),
                    )
                    .await?;
                    Ok((Box::new(tunnel.into_stream()) as Stream, Duration::ZERO, Way::Jump))
                }
                None => {
                    let began = std::time::Instant::now();
                    let stream = tcp(&host, port).await.map_err(|err| crate::tailnet::system_failed(&host, err))?;
                    Ok((Box::new(stream) as Stream, began.elapsed(), Way::System))
                }
            }
        }
    };
    let own = (params.host.clone(), params.port);
    // An address that got through one way says nothing of another: through
    // a jump host, the jump host's network is the one that reached it.
    let way = params.jump.as_ref().map_or(String::new(), |jump| format!("via {}@{}:{}", jump.user, jump.host, jump.port));
    let candidates = addresses::candidates(&params.host, params.port, &way, &params.other_addresses);
    let several = candidates.len() > 1;
    // Through a jump host one address at a time: each the jump host
    // connects to stays open there until the session ends, won or not.
    let one_at_a_time = params.jump.is_some();
    let (dial, address, reached_by) =
        match transport(&config, &own, candidates, one_at_a_time, &params.known_host, &seen, reach).await {
            Ok(reached) => reached,
            Err(err) => {
                // A jump host that would not have this one says why, rather
                // than each address the same; one whose key is to approve
                // asks for that now, no other way having got through.
                if let Some(Some(Err(failed))) = jump_login.as_ref().map(|login| login.peek()) {
                    if let Some(asked) = failed.downcast_ref::<JumpKeyAsked>() {
                        if let Some(expected) = &asked.expected {
                            deliver(Net::HostKeyChanged(HostKeyChange {
                                request_id: params.request_id.clone(),
                                expected: expected.clone(),
                                fingerprint: asked.fingerprint.clone(),
                                jump: true,
                            }));
                        } else {
                            deliver(Net::HostKeyRequired {
                                request_id: params.request_id.clone(),
                                fingerprint: asked.fingerprint.clone(),
                                jump: true,
                                address: asked.address.clone(),
                            });
                        }
                    }
                    return Err(anyhow!("{failed:#}"));
                }
                if several {
                    addresses::forget_reached(&own.0, own.1, &way);
                }
                return Err(err);
            }
        };
    let _through = match (reached_by, jump_login.as_ref().and_then(|login| login.peek())) {
        (Way::Jump, Some(Ok(session))) => Some(Arc::clone(session)),
        _ => None,
    };
    drop(jump_login);
    if dial.is_err() {
        if let Some(fingerprint) = seen.lock().unwrap().clone() {
            match &params.known_host {
                Some(expected) if address == own && expected != &fingerprint => {
                    deliver(Net::HostKeyChanged(HostKeyChange {
                        request_id: params.request_id.clone(),
                        expected: expected.clone(),
                        fingerprint,
                        jump: false,
                    }));
                }
                None => deliver(Net::HostKeyRequired {
                    request_id: params.request_id.clone(),
                    fingerprint,
                    jump: false,
                    address: (address != own).then(|| addresses::shown(&address, params.port)),
                }),
                Some(_) => {}
            }
        }
    }
    let mut session = dial.context("ssh transport")?;
    sign_in(&mut session, &params.user, &params.auth, "the host", (&params.host, params.port)).await?;
    if several {
        addresses::remember_reached(&own.0, own.1, &way, &address);
    }
    let via = (address != own).then(|| addresses::shown(&address, params.port));
    Ok(SignedIn {
        session,
        _through,
        via,
        way: reached_by,
        reached: address.0,
    })
}

/// The SSH session the channels beside the protocol open on, as it stands.
/// With SSH carrying the protocol it is that session, for as long as the
/// connection lasts; with QUIC carrying it, the one signed in to beside it,
/// signed in to again once lost (`carry`).
#[derive(Clone)]
enum Beside {
    Up(Rc<client::Handle<HostKeyCheck>>),
    /// Being signed in to.
    Coming,
    /// Not there, and why; `on_demand` when a channel that asks for it has
    /// it signed in to again.
    Down { why: String, on_demand: bool },
}

/// What a channel on the session beside QUIC ends with when that session
/// is lost while it runs.
const SIDE_LOST: &str = "the SSH session beside QUIC was lost";

/// How often the session beside QUIC is looked at, to see whether it ended:
/// often while it is new (`SIDE_RETRY`), as a host that drops each new
/// session is found out by how soon it does; seldom after, as a channel
/// that finds it ended has it looked at anyway (`Side::session`), and each
/// look wakes the phone.
const SIDE_CHECK: Duration = Duration::from_secs(5);
const SIDE_CHECK_SETTLED: Duration = Duration::from_secs(30);

/// The least time between two sign-ins beside QUIC that channels asked
/// for; and how long a session beside QUIC must have lasted for its loss
/// to have it signed in to again at once (`carry`).
const SIDE_RETRY: Duration = Duration::from_secs(10);

/// The session beside the protocol, as the channels see it, where they ask
/// for it while it is down, and where they say it may be gone.
#[derive(Clone)]
struct Side {
    commands: Rc<tokio::sync::OnceCell<Option<Cli>>>,
    now: tokio::sync::watch::Receiver<Beside>,
    want: UnboundedSender<()>,
    suspect: UnboundedSender<Rc<client::Handle<HostKeyCheck>>>,
}

impl Side {
    /// All auxiliary channels share the same answer for this connection.
    /// A failed probe propagates to the caller without choosing a shell.
    async fn commands(&self, session: &client::Handle<HostKeyCheck>) -> Result<Option<&Cli>> {
        self.commands.get_or_try_init(|| by_hand(session)).await.map(Option::as_ref)
    }

    /// The session once it is up: waited for while it is being signed in
    /// to -- each step of a sign-in has its time -- and asked for while it
    /// is down, where a channel's asking signs in again. One that ended
    /// before `carry` looked is said to be gone, and the next waited for.
    async fn session(&self) -> Result<Rc<client::Handle<HostKeyCheck>>> {
        let mut now = self.now.clone();
        let mut asked = false;
        loop {
            let state = now.borrow_and_update().clone();
            match state {
                Beside::Up(session) if session.is_closed() => {
                    if self.suspect.send(session).is_err() {
                        return Err(anyhow!("the connection ended"));
                    }
                }
                Beside::Up(session) => return Ok(session),
                Beside::Down { why, on_demand } if !on_demand || asked => return Err(anyhow!("{why}")),
                Beside::Down { .. } => {
                    asked = true;
                    if self.want.send(()).is_err() {
                        return Err(anyhow!("the connection ended"));
                    }
                }
                Beside::Coming => {}
            }
            if now.changed().await.is_err() {
                return Err(anyhow!("the connection ended"));
            }
        }
    }

    /// The session, if it is up now.
    fn up(&self) -> Option<Rc<client::Handle<HostKeyCheck>>> {
        match &*self.now.borrow() {
            Beside::Up(session) => Some(Rc::clone(session)),
            _ => None,
        }
    }

    /// Whether a channel opened on `on` -- none, for one not opened here
    /// -- is on the session as it stands.
    fn still_on(&self, on: Option<&Rc<client::Handle<HostKeyCheck>>>) -> bool {
        on.is_none_or(|on| self.up().is_some_and(|now| Rc::ptr_eq(&now, on)))
    }

    /// Once `session` is no longer the one: lost beside QUIC, while what
    /// ran on it may wait on a host that no longer answers. Over SSH it
    /// stays the one as long as the connection.
    async fn gone(&self, session: &Rc<client::Handle<HostKeyCheck>>) {
        let mut now = self.now.clone();
        loop {
            if !self.still_on(Some(session)) || now.changed().await.is_err() {
                return;
            }
        }
    }

    /// What a channel on `session` came to. A step the host did not answer
    /// in time says the session may be gone without a word -- a NAT that
    /// forgot it, with no keepalive to find that out -- and has it looked
    /// at (`carry`).
    fn came_to<T>(&self, session: &Rc<client::Handle<HostKeyCheck>>, result: &Result<T>) {
        if result.as_ref().is_err_and(timed_out) {
            self.doubt(session);
        }
    }

    /// `session` gave no sign of life when it should have: it is looked at
    /// (`carry`).
    fn doubt(&self, session: &Rc<client::Handle<HostKeyCheck>>) {
        let _ = self.suspect.send(Rc::clone(session));
    }
}

/// Whether signing in with `auth` may need someone to answer: a security
/// key waits for a touch. Beside QUIC, such a sign-in is made only when a
/// channel asks for it. A key file kept under a passphrase is told by its
/// public part, as `sign_in` opens it as a security key's.
fn needs_someone(auth: &Auth) -> bool {
    match auth {
        Auth::KeyPath(path) => read_security_key(path).is_some(),
        Auth::KeyPem { pem, .. } => crate::security_key::public_of(pem).is_some(),
        Auth::Password(_) => false,
    }
}

/// What a sign-in that would fail the same again says it failed of: the
/// login refused, the key to approve or changed, the key unreadable, a
/// security key's sheet cancelled or no key come -- signing in again would
/// only put the sheet up again.
pub(crate) const SIGN_IN_LASTING: &[&str] = &[
    "refused the login",
    "host key",
    "key changed",
    "authentication",
    "permission denied",
    "private key",
    "loading the key",
    "passphrase",
    "security key",
];

/// Whether a sign-in that failed so would fail again (`SIGN_IN_LASTING`).
fn fails_again(err: &anyhow::Error) -> bool {
    let said = format!("{err:#}").to_ascii_lowercase();
    SIGN_IN_LASTING.iter().any(|word| said.contains(word))
}

/// Whether a sign-in failed over the host's key: changed, or not approved.
/// Beside QUIC that ends the connection, as it does over SSH: what the
/// host's key says is never left unheard while QUIC goes on.
fn key_refused(err: &anyhow::Error) -> bool {
    let said = format!("{err:#}");
    said.contains("the host's key changed") || said.contains("host key approval required")
}

/// A sign-in, as the session beside QUIC is made.
type SigningIn<'a> = std::pin::Pin<Box<dyn Future<Output = Result<SignedIn>> + 'a>>;

/// What carries the protocol.
enum Carrier {
    /// The proxy, run on this channel of the session, and what the channel
    /// said first if that was taken already (`start_proxy`); the session's
    /// end is the connection's.
    Ssh(russh::Channel<client::Msg>, Option<ChannelMsg>),
    /// A QUIC stream to the host's mux server (`quic`).
    Quic(crate::quic::Carried),
}

/// The SSH session beside the protocol as `carry` starts.
enum SideStart<'a> {
    /// Signed in to; with SSH carrying the protocol, the session it runs
    /// on.
    Up(client::Handle<HostKeyCheck>),
    /// Being signed in to, beside a reconnect over QUIC.
    Signing(SigningIn<'a>),
    /// Signing in failed, beside a reconnect over QUIC.
    Failed(anyhow::Error),
}

async fn run(
    params: SshParams,
    out_rx: UnboundedReceiver<Out>,
    deliver: &dyn Fn(Net),
) -> Result<String> {
    // A key forgotten where the core was not told leaves nothing of what
    // was said under it to come back with.
    crate::quic::unapproved(&params);
    let target = crate::quic::target(&params);
    let mut sign_in: SigningIn<'_> = Box::pin(signed_in(&params, deliver));
    // A reconnect with what the host's server said last time goes over QUIC
    // at once, the SSH sign-in beside it: for the channels only SSH carries,
    // and to fall back on. A security key's sign-in waits for a touch, as
    // every connection's has: it goes first.
    let mut signed = None;
    let redial = target
        .as_ref()
        .filter(|_| !needs_someone(&params.auth))
        .and_then(crate::quic::redial);
    if let Some(redial) = redial {
        // Once signed in, QUIC has its head start and no more: where it
        // does not answer, the server is asked again over SSH, as on a
        // first connection.
        let wait = redial.head_start;
        let target = redial.target().clone();
        let head_start = tokio::time::sleep(wait);
        tokio::pin!(head_start);
        let dial = redial.dial();
        tokio::pin!(dial);
        let carried = loop {
            tokio::select! {
                carried = &mut dial => break carried.ok(),
                done = &mut sign_in, if signed.is_none() => match done {
                    // What the host's key says is heard out, QUIC or not,
                    // and what would come back without SSH goes with it.
                    Err(err) if key_refused(&err) => {
                        target.asked_again();
                        return Err(err);
                    }
                    // Signed in another way than QUIC went last time --
                    // through the app's tailnet now, or no longer: the
                    // server is asked again over SSH, as on a first
                    // connection, the way the sign-in went.
                    Ok(done) if !same_way(target.path(), done.way) => {
                        log::info!("{}: signed in another way than last time; asking over SSH", target.log);
                        target.asked_again();
                        signed = Some(Ok(done));
                        break None;
                    }
                    done => signed = Some(done),
                },
                () = &mut head_start, if matches!(signed, Some(Ok(_))) => {
                    log::info!("{}: SSH signed in first after a {wait:?} head start", target.log);
                    break None;
                }
            }
        };
        if let Some(carried) = carried {
            let via = signed.as_ref().and_then(|done| done.as_ref().ok()).and_then(|done| done.via.clone());
            let _path = {
                let path = Arc::new(carried.dialed.clone());
                network::note(|s| {
                    s.connected(carried.target.path().label(), Some(&path));
                    if let Some(Ok(done)) = &signed { s.ssh_path(Some(done.way.label())); }
                });
                path
            };
            let side = match signed {
                Some(Ok(done)) => SideStart::Up(done.session),
                Some(Err(err)) => SideStart::Failed(err),
                None => SideStart::Signing(sign_in),
            };
            let cli = Some(carried.cli.clone());
            deliver(Net::Connected {
                via,
                quic: Some(carried.target.path().clone()),
                windows: by_name(cli.as_ref()),
            });
            return carry(&params, deliver, out_rx, Carrier::Quic(carried), side, None, cli).await;
        }
    }
    let SignedIn {
        session,
        _through,
        via,
        way,
        reached,
    } = match signed {
        Some(done) => done?,
        None => sign_in.await?,
    };

    let mut channel = bounded("opening a session channel", session.channel_open_session()).await?;
    // The CLI, when it was looked for, runs the chat's bridge too.
    let mut cli = None;
    let command = if params.remote_command.trim().is_empty() {
        let found = find_cli(&session).await?;
        let command = found.mux("proxy");
        cli = Some(found);
        command
    } else {
        params.remote_command.clone()
    };
    // QUIC, where the host may have it: asked for over this session, the
    // proxy started beside it should it take long. It goes the way the
    // sign-in went: over the phone's own network, at those of the host's
    // names the app's own node does not have; or through the node, where
    // the person lets it, to the machine the sign-in reached. Never through
    // a jump host.
    let routed = target.and_then(|target| match way {
        Way::System => Some(target.over_system_network()?.reached_by(&reached)),
        Way::Tailnet { nodes_gone } => Some(target.through_tailnet(&reached)?.signed_in_through(nodes_gone)),
        Way::Jump => None,
    });
    let took = match (routed.filter(crate::quic::Target::may_try), &cli) {
        (Some(target), Some(found)) => over_ssh(&session, &mut channel, &command, target, found).await?,
        _ => {
            bounded("exec", channel.exec(true, command)).await?;
            Took::Proxy(None)
        }
    };
    let carrier = match took {
        Took::Quic(carried) => {
            // The proxy's channel, started or not, goes.
            let _ = channel.close().await;
            Carrier::Quic(carried)
        }
        Took::Proxy(first) => Carrier::Ssh(channel, first),
    };
    let quic = match &carrier {
        Carrier::Quic(carried) => Some(carried.target.path().clone()),
        Carrier::Ssh(..) => None,
    };
    let _path = {
        let path = match &carrier {
            Carrier::Quic(carried) => Some(Arc::new(carried.dialed.clone())),
            Carrier::Ssh(..) => None,
        };
        network::note(|s| {
            s.connected(way.label(), path.as_ref());
            s.ssh_path(Some(way.label()));
        });
        path
    };
    deliver(Net::Connected {
        via,
        quic,
        windows: by_name(cli.as_ref()),
    });
    carry(
        &params,
        deliver,
        out_rx,
        carrier,
        SideStart::Up(session),
        _through,
        cli,
    )
    .await
}

/// What carries the protocol, as `over_ssh` leaves it.
enum Took {
    Quic(crate::quic::Carried),
    /// The proxy, started on the channel, and what the channel said first
    /// when that was more than that it started.
    Proxy(Option<ChannelMsg>),
}

/// Starts the proxy `command` on `channel`: there once the host says it
/// runs it -- or says anything at all on the channel, which is handed on.
async fn start_proxy(channel: &mut russh::Channel<client::Msg>, command: &str) -> Result<Option<ChannelMsg>> {
    bounded("exec", channel.exec(true, command)).await?;
    match tokio::time::timeout(STEP, channel.wait()).await {
        Err(_) => Err(anyhow::Error::new(TimedOut("starting the proxy"))),
        Ok(None) => Err(anyhow!("the proxy's channel closed as it started")),
        Ok(Some(ChannelMsg::Success)) => Ok(None),
        Ok(Some(ChannelMsg::Failure)) => Err(anyhow!("the host would not start the proxy")),
        Ok(Some(first)) => Ok(Some(first)),
    }
}

/// Asks the host's mux server for QUIC over `session`, through its CLI
/// `cli`, and connects. Should QUIC not connect within its head start, the
/// proxy `command` is started on `channel` beside it, and the first there
/// carries the protocol: QUIC's connection, or the proxy once the host
/// says it runs. A QUIC dial the proxy got ahead of is left to end by
/// itself, and closed if it connects.
///
/// Whatever the server said before goes (`Target::asked_again`). QUIC
/// failing has it wait a while for this host -- unless what failed was
/// finding its mux server at all, which says nothing about QUIC.
async fn over_ssh(
    session: &client::Handle<HostKeyCheck>,
    channel: &mut russh::Channel<client::Msg>,
    command: &str,
    target: crate::quic::Target,
    cli: &Cli,
) -> Result<Took> {
    target.asked_again();
    // Only a reconnect with this host's ticket reuses a client key.
    // A different server must never receive the same client identifier.
    let asked = match thinkterm_quic::Identity::generate() {
        Ok(identity) => quic_creds(session, cli, &identity).await.map(|asked| (identity, asked)),
        Err(err) => Err(err),
    };
    let (identity, asked) = match asked {
        Ok(asked) => asked,
        Err(err) => {
            if crate::quic::no_mux_server(&err) {
                network::note(|s| s.quic_failed("mux server unavailable"));
                log::info!("{}: mux server unavailable; staying on SSH", target.log);
            } else if timed_out(&err) {
                target.not_connected("SSH channel timed out");
            } else {
                target.not_connected("QUIC credentials unavailable");
            }
            return Ok(Took::Proxy(start_proxy(channel, command).await?));
        }
    };
    let mut dial = tokio::spawn(crate::quic::dial(
        identity,
        asked,
        target.clone(),
        cli.clone(),
    ));
    enum Raced {
        Quic(crate::quic::Carried),
        QuicFailed(anyhow::Error),
        Proxy(Result<Option<ChannelMsg>>),
    }
    // Told to start the proxy before the head start is out.
    let now = tokio::sync::Notify::new();
    let mut proxy = std::pin::pin!(async {
        tokio::select! {
            () = tokio::time::sleep(crate::quic::HEAD_START) => {}
            () = now.notified() => {}
        }
        start_proxy(channel, command).await
    });
    let raced = tokio::select! {
        dialed = &mut dial => match dialed {
            Ok(Ok(carried)) => Raced::Quic(carried),
            Ok(Err(err)) => Raced::QuicFailed(err),
            Err(_) => Raced::QuicFailed(anyhow!("the QUIC dial ended")),
        },
        started = &mut proxy => Raced::Proxy(started),
    };
    match raced {
        Raced::Quic(carried) => Ok(Took::Quic(carried)),
        // SSH carries it, at once.
        Raced::QuicFailed(err) => {
            target.not_connected(failure_kind(&err));
            now.notify_one();
            Ok(Took::Proxy(proxy.await?))
        }
        Raced::Proxy(Ok(first)) => {
            log::info!(
                "{}: SSH proxy started first after a {:?} head start",
                target.log,
                crate::quic::HEAD_START
            );
            tokio::spawn(async move {
                match dial.await {
                    Ok(Ok(carried)) => {
                        log::info!("{}: closing late connection after SSH proxy started", target.log);
                        crate::quic::let_go(&carried);
                    }
                    Ok(Err(err)) => target.not_connected(failure_kind(&err)),
                    Err(_) => {}
                }
            });
            Ok(Took::Proxy(first))
        }
        // The proxy did not start: QUIC may still get there.
        Raced::Proxy(Err(why)) => match dial.await {
            Ok(Ok(carried)) => Ok(Took::Quic(carried)),
            Ok(Err(err)) => {
                target.not_connected(failure_kind(&err));
                Err(why)
            }
            Err(_) => Err(why),
        },
    }
}

/// Asks the host's mux server, through its CLI `cli` over `session`, to let
/// `identity` in over QUIC, within `CREDS_TIMEOUT`: what it answered,
/// checked. Of stderr only one thing is taken, that there is no server to
/// ask, and the rest dropped: it can contain user names, paths and commands.
async fn quic_creds(
    session: &client::Handle<HostKeyCheck>,
    cli: &Cli,
    identity: &thinkterm_quic::Identity,
) -> Result<crate::quic::Asked> {
    let command = crate::quic::creds_command(cli, identity);
    let mut channel = bounded("opening a channel for QUIC", session.channel_open_session()).await?;
    let read = async {
        bounded("asking for QUIC", channel.exec(true, command)).await?;
        let (mut out, mut err, mut status) = (Vec::new(), String::new(), None);
        loop {
            match channel.wait().await {
                Some(ChannelMsg::Data { data }) => {
                    out.extend_from_slice(&data);
                    anyhow::ensure!(out.len() <= crate::quic::CREDS_MAX, "the host said more than a QUIC answer");
                }
                Some(ChannelMsg::ExtendedData { data, .. }) => {
                    keep_end(&mut err, &data, crate::quic::CREDS_MAX)
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => status = Some(exit_status),
                Some(ChannelMsg::Close) | None => break,
                Some(_) => {}
            }
        }
        crate::quic::read_creds(&out, status, says_not_running(&err, true))
    };
    let asked = match tokio::time::timeout(crate::quic::CREDS_TIMEOUT, read).await {
        Ok(asked) => asked,
        Err(_) => Err(anyhow::Error::new(TimedOut("asking for QUIC"))),
    };
    // Its end, whether it ended by itself or not.
    let _ = channel.close().await;
    asked
}

/// Whether the QUIC connection `dialed` has heard from its server since it
/// had heard `before` datagrams, within `PROBE_WAIT`.
async fn heard_since(dialed: thinkterm_quic::Dialed, before: u64) -> bool {
    let until = tokio::time::Instant::now() + PROBE_WAIT;
    loop {
        if dialed.datagrams_in() > before {
            return true;
        }
        if tokio::time::Instant::now() >= until {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The next message on the proxy's channel, the one taken already
/// (`start_proxy`) first; never without a channel.
async fn ssh_read(reader: &mut Option<russh::ChannelReadHalf>, first: &mut Option<ChannelMsg>) -> Option<ChannelMsg> {
    if let Some(first) = first.take() {
        return Some(first);
    }
    match reader {
        Some(reader) => reader.wait().await,
        None => std::future::pending().await,
    }
}

/// The next bytes on the QUIC stream; never without one.
async fn quic_read(
    stream: &mut Option<futures::io::ReadHalf<thinkterm_quic::QuicStream>>,
    buf: &mut [u8],
) -> std::io::Result<usize> {
    match stream {
        Some(stream) => futures::AsyncReadExt::read(stream, buf).await,
        None => std::future::pending().await,
    }
}

/// How much of the end of the proxy's stderr is kept, for the reason it
/// ended.
const PROXY_ERR_KEPT: usize = 4 << 10;

/// Why no connection is made to a Windows computer without ThinkTerm. The apps
/// know it by its words, and below them say what to do in the person's language.
pub(crate) const NO_ANSWER: &str = "no thinkterm answers on the host";

/// Why the connection to a Windows computer ends that has no session server
/// to speak with (`Cli::mux`).
pub(crate) const NO_SERVER: &str = "no session server is running on the host; open ThinkTerm there";

/// Carries the protocol between the core and the host until either ends,
/// with the channels beside it -- the tab icons, uploads, probes, the
/// chat, the server status page -- on the SSH session beside it.
///
/// With SSH carrying the protocol the session's end is the connection's.
/// With QUIC carrying it the session is signed in to again once lost,
/// while QUIC goes on (`Beside`): at once where nobody need answer it,
/// otherwise when a channel asks for it.
async fn carry<'a>(
    params: &'a SshParams,
    deliver: &'a dyn Fn(Net),
    mut out_rx: UnboundedReceiver<Out>,
    carrier: Carrier,
    side: SideStart<'a>,
    _through: Option<Arc<client::Handle<HostKeyCheck>>>,
    cli: Option<Cli>,
) -> Result<String> {
    // The SSH session beside the protocol, as the channels see it, and
    // the sign-in under way for it.
    let quic_log = match &carrier {
        Carrier::Quic(carried) => Some(carried.target.log),
        Carrier::Ssh(..) => None,
    };
    let side_failure = |err: &anyhow::Error| {
        let permanent = fails_again(err);
        if let Some(log) = quic_log {
            let reason = if permanent {
                "authentication failed"
            } else if timed_out(err) {
                "timed out"
            } else {
                failure_kind(err)
            };
            network::note(|s| s.ssh_failed(reason));
            log::info!("{log}: parallel SSH sign-in failed: {reason}");
        }
        Beside::Down {
            why: format!("the SSH session beside QUIC: {err:#}"),
            on_demand: !permanent,
        }
    };
    let mut signing: Option<SigningIn<'a>> = None;
    let start = match side {
        SideStart::Up(session) => Beside::Up(Rc::new(session)),
        SideStart::Signing(sign_in) => {
            signing = Some(sign_in);
            Beside::Coming
        }
        SideStart::Failed(err) => side_failure(&err),
    };
    // When the session beside it last came up.
    let mut side_up_at = matches!(start, Beside::Up(_)).then(tokio::time::Instant::now);
    let (side_tx, side_now) = tokio::sync::watch::channel(start);
    let (want_tx, mut want_rx) = unbounded_channel::<()>();
    let (suspect_tx, mut suspect_rx) = unbounded_channel::<Rc<client::Handle<HostKeyCheck>>>();
    let side = Side {
        commands: Rc::new(tokio::sync::OnceCell::new_with(cli.clone().map(Some))),
        now: side_now,
        want: want_tx,
        suspect: suspect_tx,
    };
    // When a sign-in beside QUIC last started.
    let mut signed_in_at = tokio::time::Instant::now();
    let eager = !needs_someone(&params.auth);
    // When the session beside QUIC is next looked at (`SIDE_CHECK`).
    let side_check = tokio::time::sleep(SIDE_CHECK);
    tokio::pin!(side_check);

    // Files go on channels of their own, opened here where the session is;
    // so do the other asks beside the protocol.
    let (upload_tx, mut upload_rx) = unbounded_channel::<Out>();
    // A look at whether QUIC still carries: the datagrams heard before it
    // was asked.
    let (probe_tx, mut probe_rx) = unbounded_channel::<u64>();
    // A write waits for the remote's window, and the window only grows
    // through messages the reader takes in. So the writer runs apart from
    // the reader, and a stalled write never stops the reading.
    let (mut ssh_in, mut ssh_first) = (None, None);
    let mut quic_in = None;
    let mut quic = None;
    let mut sender = match carrier {
        Carrier::Ssh(channel, first) => {
            let (reader, writer) = channel.split();
            (ssh_in, ssh_first) = (Some(reader), first);
            tokio::spawn(async move {
                // Whether it was let go of for want of an answer.
                let mut unanswered = false;
                // Whether a write was given up on, let go of while it
                // waited (`let_go_of`): the channel's end would wait
                // behind it.
                let mut stuck = false;
                while let Some(out) = out_rx.recv().await {
                    match out {
                        Out::Bytes(bytes, mark) => {
                            let write = async {
                                let mut left = &bytes[..];
                                while !left.is_empty() {
                                    let n = left.len().min(UPLOAD_CHUNK);
                                    writer.data(&left[..n]).await.context("writing to the channel")?;
                                    left = &left[n..];
                                    mark.advanced(Instant::now(), left.is_empty());
                                }
                                Ok::<(), anyhow::Error>(())
                            };
                            let wrote = tokio::select! {
                                biased;
                                wrote = write => Some(wrote),
                                () = let_go_of(&out_rx) => None,
                            };
                            let Some(wrote) = wrote else {
                                (unanswered, stuck) = (let_go_unanswered(&mut out_rx), true);
                                break;
                            };
                            wrote?;
                            crate::performance::bytes(|t| &t.mux_tx, bytes.len() as u64);
                        }
                        Out::Close => break,
                        Out::Unanswered => {
                            unanswered = true;
                            break;
                        }
                        beside => {
                            let _ = upload_tx.send(beside);
                        }
                    }
                }
                if !stuck {
                    finish_ssh(async {
                        let _ = writer.eof().await;
                        let _ = writer.close().await;
                    }).await;
                }
                Ok::<bool, anyhow::Error>(unanswered)
            })
        }
        Carrier::Quic(carried) => {
            let crate::quic::Carried { stream, dialed, target, began, .. } = carried;
            let (reader, mut writer) = futures::AsyncReadExt::split(stream);
            quic_in = Some(reader);
            let probing = Arc::new(dialed.clone());
            quic = Some((dialed, target, began));
            let mut ping = Vec::new();
            codec::Pdu::Ping(codec::Ping {}).encode(&mut ping, 0).context("encoding a ping")?;
            tokio::spawn(async move {
                use futures::AsyncWriteExt as _;
                let mut unanswered = false;
                // As over SSH: a write let go of while it waited for the
                // stream's window, and the end it would wait behind.
                let mut stuck = false;
                while let Some(out) = out_rx.recv().await {
                    let wrote = match out {
                        Out::Bytes(bytes, mark) => {
                            if bytes.len() > UPLOAD_CHUNK { mark.watch_bulk(&probing); }
                            let write = async {
                                let mut left = &bytes[..];
                                while !left.is_empty() {
                                    let n = writer.write(left).await.context("writing over QUIC")?;
                                    anyhow::ensure!(n > 0, "QUIC stream closed while writing");
                                    left = &left[n..];
                                    mark.advanced(Instant::now(), left.is_empty());
                                }
                                Ok::<(), anyhow::Error>(())
                            };
                            let wrote = tokio::select! {
                                biased;
                                wrote = write => Some(wrote),
                                () = let_go_of(&out_rx) => None,
                            };
                            if matches!(wrote, Some(Ok(()))) {
                                crate::performance::bytes(|t| &t.mux_tx, bytes.len() as u64);
                            }
                            wrote
                        }
                        // The server answers a ping; anything heard from it
                        // after says it is still there. Written between
                        // whole PDUs, as everything here is.
                        Out::Probe => {
                            let _ = probe_tx.send(probing.datagrams_in());
                            let wrote = tokio::select! {
                                biased;
                                wrote = writer.write_all(&ping) => Some(Ok(wrote.unwrap_or(()))),
                                () = let_go_of(&out_rx) => None,
                            };
                            let _ = upload_tx.send(Out::Probe);
                            wrote
                        }
                        Out::Close => break,
                        Out::Unanswered => {
                            unanswered = true;
                            break;
                        }
                        beside => {
                            let _ = upload_tx.send(beside);
                            Some(Ok(()))
                        }
                    };
                    let Some(wrote) = wrote else {
                        (unanswered, stuck) = (let_go_unanswered(&mut out_rx), true);
                        break;
                    };
                    wrote?;
                }
                if !stuck {
                    let _ = writer.close().await;
                }
                Ok::<bool, anyhow::Error>(unanswered)
            })
        }
    };
    let over_quic = quic.is_some();
    // Whether the server sent anything over QUIC.
    let mut answered = false;
    let mut buf = vec![0u8; 64 * 1024];
    // The end of what the command said and how it ended: the reason a
    // session that dies at once gives, instead of a bare "ended".
    let (mut last_err, mut exit) = (String::new(), None);
    // The host's tab icons come on channels of their own while the
    // terminal is already in use.
    let cards = side_icons(&side);
    tokio::pin!(cards);
    let mut cards_read = false;
    // Whether they failed for want of a session, and are read again on
    // the next.
    let mut cards_wanting = false;
    // How many uploads are under way, and when the host last took more of
    // one in: a probe stuck behind their data is no sign of a dead
    // connection while they go on moving (`UPLOAD_STILL`).
    let going = std::cell::Cell::new(0usize);
    let moved = std::cell::Cell::new(None::<std::time::Instant>);
    // Uploads under way, each on its channel while the terminal goes on,
    // and those waiting their turn.
    let mut uploads = futures::stream::FuturesUnordered::new();
    let mut waiting = std::collections::VecDeque::new();
    // One cleanup channel at a time, beside normal uploads and the chat.
    let mut discards = std::collections::VecDeque::<(u64, DraftFile)>::new();
    let mut discarding = futures::stream::FuturesUnordered::new();
    // Each one's word that it was given up, until it ends.
    let mut cancels: std::collections::HashMap<u64, tokio::sync::watch::Sender<bool>> = Default::default();
    // A look at whether the SSH session still carries anything: a channel
    // opened and closed again, which needs the host's answer.
    let mut probes = futures::stream::FuturesUnordered::new();
    // And at whether QUIC does.
    let mut quic_probes = futures::stream::FuturesUnordered::new();
    // The chat's channel, in a future of its own polled with the protocol.
    let (chat_tx, chat_rx) = unbounded_channel::<ChatAsk>();
    let chats = run_chat(&side, cli.clone(), params.remote_command.clone(), chat_rx, deliver);
    tokio::pin!(chats);
    let mut chats_done = false;
    // The server status page's channels, likewise.
    let (monitor_tx, monitor_rx) = unbounded_channel::<MonitorAsk>();
    let monitors = run_monitor(&side, monitor_rx, deliver);
    tokio::pin!(monitors);
    let mut monitors_done = false;
    // And the files page's.
    let (files_tx, files_rx) = unbounded_channel::<files::Ask>();
    let files = files::run_files(&side, files_rx, deliver);
    tokio::pin!(files);
    let mut files_done = false;
    let start =
        |id: u64,
         name: String,
         path: String,
         draft: bool,
         folder: Option<String>,
         cancels: &mut std::collections::HashMap<u64, tokio::sync::watch::Sender<bool>>| {
            let (cancel_tx, cancel) = tokio::sync::watch::channel(false);
            cancels.insert(id, cancel_tx);
            let (side, moved) = (&side, &moved);
            async move {
                // Told at each hundredth, not at each message.
                let last = std::cell::Cell::new(u64::MAX);
                let progress = |sent: u64, total: u64| {
                    let step = if total == 0 { 100 } else { sent * 100 / total };
                    if last.replace(step) != step {
                        deliver(Net::UploadProgress { id, sent, total });
                    }
                };
                let took = || {
                    moved.set(Some(Instant::now()));
                    if !over_quic {
                        deliver(Net::Window { upload: true });
                    }
                };
                // Given up while it waits for the session, it ends there.
                let session = tokio::select! {
                    biased;
                    () = given_up(&cancel) => Err(anyhow!("cancelled")),
                    session = side.session() => session,
                };
                let result = match session {
                    Ok(session) => {
                        let send = async {
                            let cli = tokio::select! {
                                biased;
                                () = given_up(&cancel) => Err(anyhow!("cancelled")),
                                known = side.commands(&session) => known,
                            }?;
                            upload(&session, cli, &name, &path, draft, folder.as_deref(), &cancel, &progress, &took).await
                        };
                        // Its session lost beside QUIC, it ends with it: the
                        // host it was writing to may no longer answer.
                        let result = tokio::select! {
                            result = send => result,
                            () = side.gone(&session) => Err(anyhow!(SIDE_LOST)),
                        };
                        side.came_to(&session, &result);
                        result
                    }
                    Err(err) => Err(err),
                };
                (id, result.map_err(|err| format!("{err:#}")))
            }
        };
    // A look at whether the session `session` still answers: a channel
    // opened and closed again.
    let look_at = |session: Rc<client::Handle<HostKeyCheck>>| {
        let (going, moved) = (&going, &moved);
        async move {
            let alive = async {
                let asked = std::time::Instant::now();
                let open = session.channel_open_session();
                tokio::pin!(open);
                loop {
                    match tokio::time::timeout(PROBE_WAIT, &mut open).await {
                        Ok(Ok(channel)) => {
                            let _ = channel.close().await;
                            return true;
                        }
                        // Turned down -- the host allows only so many
                        // channels -- but answered: the connection carries.
                        Ok(Err(russh::Error::ChannelOpenFailure(_))) => return true,
                        Ok(Err(_)) => return false,
                        // No answer yet: behind uploads that go on moving,
                        // it is waited for.
                        Err(_) => {
                            let since = moved.get().map_or(asked, |at| at.max(asked));
                            if going.get() == 0 || since.elapsed() >= UPLOAD_STILL {
                                return false;
                            }
                        }
                    }
                }
            }
            .await;
            (alive, session)
        }
    };
    // The session beside QUIC is lost: it says so, and is signed in to
    // again at once where nobody need answer -- unless sessions keep being
    // lost soon after they came up, as on a host that drops each new one:
    // after the second such loss in a row, once a channel asks for it.
    let mut quick_losses = 0u32;
    let mut lose_side = |why: &'static str,
                         up_at: Option<tokio::time::Instant>,
                         signing: &mut Option<SigningIn<'a>>,
                         signed_in_at: &mut tokio::time::Instant| {
        network::note(|s| s.ssh_failed(why));
        if let Some(log) = quic_log {
            log::info!("{log}: {why}");
        }
        quick_losses = match up_at.is_some_and(|at| at.elapsed() >= SIDE_RETRY) {
            true => 0,
            false => quick_losses.saturating_add(1),
        };
        if eager && quick_losses <= 1 && signing.is_none() {
            *signing = Some(Box::pin(signed_in(params, deliver)));
            *signed_in_at = tokio::time::Instant::now();
            side_tx.send_replace(Beside::Coming);
        } else {
            side_tx.send_replace(Beside::Down {
                why: why.to_string(),
                on_demand: true,
            });
        }
    };
    // Whether the core closed it, or a probe found it gone; and whether
    // the writer ended, however it did.
    let (mut let_go, mut probed_gone, mut writer_ended) = (false, false, false);
    // Let go of for want of an answer (`Out::Unanswered`).
    let mut unanswered = false;
    let ended: Result<String> = loop {
        if discarding.is_empty() {
            if let Some((id, file)) = discards.pop_front() {
                let side = &side;
                discarding.push(async move {
                    let removed = match side.session().await {
                        Ok(session) => file.discard(&session).await,
                        Err(_) => false,
                    };
                    (id, removed)
                });
            }
        }
        tokio::select! {
            Some((id, removed)) = futures::StreamExt::next(&mut discarding), if !discarding.is_empty() => {
                deliver(Net::DraftDiscarded { id, removed });
            }
            (read, wanting) = &mut cards, if !cards_read => {
                cards_read = true;
                cards_wanting = wanting;
                deliver(Net::TabIcons(read.map_err(|err| format!("{err:#}"))));
            }
            Some(asked) = upload_rx.recv() => match asked {
                Out::DiscardDraft { id, file } => discards.push_back((id, file)),
                asked @ (Out::Upload { .. } | Out::UploadTo { .. }) => {
                    let (id, name, path, draft, folder) = match asked {
                        Out::Upload { id, name, path, draft } => (id, name, path, draft, None),
                        Out::UploadTo { id, name, path, folder } => (id, name, path, false, Some(folder)),
                        _ => unreachable!("one of the two"),
                    };
                    if uploads.len() < UPLOADS_AT_ONCE {
                        uploads.push(start(id, name, path, draft, folder, &mut cancels));
                        going.set(uploads.len());
                    } else {
                        waiting.push_back((id, name, path, draft, folder));
                    }
                }
                Out::Probe => {
                    if let Some(session) = side.up().filter(|_| probes.is_empty()) {
                        probes.push(look_at(session));
                    }
                }
                Out::CancelUpload(id) => {
                    if let Some(at) = waiting.iter().position(|(waiting, ..)| *waiting == id) {
                        waiting.remove(at);
                        deliver(Net::Uploaded { id, result: Err("cancelled".into()), draft: None });
                    } else if let Some(cancel) = cancels.get(&id) {
                        let _ = cancel.send(true);
                    }
                }
                Out::ChatOpen { pane, generation } => {
                    let _ = chat_tx.send(ChatAsk::Open { pane, generation });
                }
                Out::ChatLine { generation, line } => {
                    let _ = chat_tx.send(ChatAsk::Line { generation, line });
                }
                Out::ChatClose(generation) => {
                    let _ = chat_tx.send(ChatAsk::Close(generation));
                }
                Out::MonitorOpen { generation, watch } => {
                    let _ = monitor_tx.send(MonitorAsk::Open { generation, watch });
                }
                Out::MonitorClose(generation) => {
                    let _ = monitor_tx.send(MonitorAsk::Close(generation));
                }
                Out::Files(ask) => {
                    let _ = files_tx.send(ask);
                }
                _ => {}
            },
            () = &mut chats, if !chats_done => chats_done = true,
            () = &mut monitors, if !monitors_done => monitors_done = true,
            () = &mut files, if !files_done => files_done = true,
            // A channel on the session beside QUIC did not open in time, or
            // found it ended: it is looked at, if it is still the one. Over
            // SSH the session is the connection, which the core's own looks
            // see to: a slow channel is no reason to end it.
            Some(session) = suspect_rx.recv() => {
                if over_quic && probes.is_empty() && side.up().is_some_and(|now| Rc::ptr_eq(&now, &session)) {
                    probes.push(look_at(session));
                }
            }
            Some((alive, session)) = futures::StreamExt::next(&mut probes), if !probes.is_empty() => {
                if !alive {
                    if !over_quic {
                        // Gone without a word, as a connection is that a
                        // network change or a long sleep cut off.
                        break Ok("the connection dropped".into());
                    }
                    // Beside QUIC, only the session is gone, if it is
                    // still the one.
                    if side.up().is_some_and(|now| Rc::ptr_eq(&now, &session)) {
                        let why = match session.is_closed() {
                            true => "the SSH session beside QUIC ended",
                            false => "the SSH session beside QUIC stopped answering",
                        };
                        lose_side(why, side_up_at, &mut signing, &mut signed_in_at);
                    }
                }
            }
            Some(before) = probe_rx.recv() => {
                if let Some((dialed, ..)) = quic.as_ref().filter(|_| quic_probes.is_empty()) {
                    quic_probes.push(heard_since(dialed.clone(), before));
                }
            }
            Some(heard) = futures::StreamExt::next(&mut quic_probes), if !quic_probes.is_empty() => {
                if !heard {
                    probed_gone = true;
                    break Ok("the connection dropped".into());
                }
            }
            Some((id, result)) = futures::StreamExt::next(&mut uploads), if !uploads.is_empty() => {
                cancels.remove(&id);
                let (result, draft) = match result {
                    Ok((path, draft)) => (Ok(path), draft),
                    Err(error) => (Err(error), None),
                };
                deliver(Net::Uploaded { id, result, draft });
                if let Some((id, name, path, draft, folder)) = waiting.pop_front() {
                    uploads.push(start(id, name, path, draft, folder, &mut cancels));
                }
                going.set(uploads.len());
            }
            // The session beside QUIC, signed in to (again).
            done = async { signing.as_mut().expect("checked").await }, if signing.is_some() => {
                signing = None;
                match done {
                    Ok(done) => {
                        if let Some(log) = quic_log {
                            log::info!("{log}: parallel SSH signed in");
                        }
                        // Another way than QUIC goes -- through the app's
                        // tailnet now, or no longer: the host's next
                        // connection is asked over SSH, as a first one
                        // would be, the way it goes then.
                        if let Some((_, target, _)) = quic.as_ref() {
                            if !same_way(target.path(), done.way) {
                                target.asked_again();
                            }
                        }
                        side_up_at = Some(tokio::time::Instant::now());
                        network::note(|s| s.ssh_path(Some(done.way.label())));
                        side_check.as_mut().reset(tokio::time::Instant::now() + SIDE_CHECK);
                        side_tx.send_replace(Beside::Up(Rc::new(done.session)));
                        deliver(Net::Via(done.via));
                        // The icons wait for it, or failed for want of it.
                        if cards_read && cards_wanting {
                            cards.set(side_icons(&side));
                            cards_read = false;
                        }
                    }
                    // What the host's key says is heard out, as over SSH:
                    // the connection ends with it. Nothing is kept to come
                    // back without SSH either, so the next connection signs
                    // in first and stops at the key, as one over SSH does.
                    Err(err) if key_refused(&err) => {
                        if let Some(log) = quic_log {
                            log::info!("{log}: SSH host key rejected");
                        }
                        if let Some((_, target, _)) = quic.as_ref() {
                            target.asked_again();
                        }
                        let_go = true;
                        break Err(err);
                    }
                    Err(err) => {
                        side_tx.send_replace(side_failure(&err));
                    }
                }
            }
            // A channel wants the session beside QUIC while it is down.
            Some(()) = want_rx.recv() => {
                let down = matches!(&*side_tx.borrow(), Beside::Down { on_demand: true, .. });
                if down && signing.is_none() && signed_in_at.elapsed() >= SIDE_RETRY {
                    signing = Some(Box::pin(signed_in(params, deliver)));
                    signed_in_at = tokio::time::Instant::now();
                    side_tx.send_replace(Beside::Coming);
                } else if signing.is_none() {
                    // Not now: whoever asked hears it is still down.
                    side_tx.send_modify(|_| {});
                }
            }
            () = &mut side_check, if over_quic => {
                if side.up().is_some_and(|session| session.is_closed()) {
                    lose_side("the SSH session beside QUIC ended", side_up_at, &mut signing, &mut signed_in_at);
                }
                let every = match side_up_at.is_some_and(|at| at.elapsed() < SIDE_RETRY) {
                    true => SIDE_CHECK,
                    false => SIDE_CHECK_SETTLED,
                };
                side_check.as_mut().reset(tokio::time::Instant::now() + every);
            }
            sent = &mut sender => {
                writer_ended = true;
                break match sent {
                    Ok(Ok(given_up)) => {
                        (let_go, unanswered) = (true, given_up);
                        Ok("closed by the client".into())
                    }
                    Ok(Err(err)) => Err(err),
                    Err(err) => Err(anyhow!("the writer ended: {err}")),
                };
            }
            read = quic_read(&mut quic_in, &mut buf) => match read {
                Ok(n) if n > 0 => {
                    answered = true;
                    crate::performance::bytes(|t| &t.mux_rx, n as u64);
                    deliver(Net::Data(buf[..n].to_vec()));
                }
                ended => {
                    // The server's end crossing the core's close is the
                    // core's close all the same.
                    if sender.is_finished() {
                        if let Ok(Ok(given_up)) = (&mut sender).await {
                            (let_go, unanswered, writer_ended) = (true, given_up, true);
                            break Ok("closed by the client".into());
                        }
                    }
                    // Gone with the app's own node: no word from the server.
                    let with_node = quic.as_ref().is_some_and(|(_, target, _)| target.node_went());
                    break Ok(match ended {
                        Ok(_) if with_node => "the tailnet's node stopped".into(),
                        Ok(_) => "the host's mux server closed the connection".into(),
                        Err(err) => format!("the connection dropped: {err}"),
                    });
                }
            },
            msg = ssh_read(&mut ssh_in, &mut ssh_first) => match msg {
                Some(ChannelMsg::WindowAdjusted { .. }) => deliver(Net::Window { upload: false }),
                Some(ChannelMsg::Data { data }) => {
                    crate::performance::bytes(|t| &t.mux_rx, data.len() as u64);
                    deliver(Net::Data(data.to_vec()));
                }
                Some(ChannelMsg::ExtendedData { data, .. }) => {
                    keep_end(&mut last_err, &data, PROXY_ERR_KEPT);
                    // Said below, in words without the path this names.
                    if !says_not_running(&last_err, by_name(cli.as_ref())) {
                        deliver(Net::Stderr(String::from_utf8_lossy(&data).to_string()))
                    }
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => {
                    exit = Some(exit_status);
                    deliver(Net::Exit(exit_status))
                }
                Some(ChannelMsg::Eof) => {}
                // The session itself ended under the channel, with no
                // word from the host: the connection was cut.
                None if exit.is_none() => break Ok("the connection dropped".into()),
                Some(ChannelMsg::Close) | None if says_not_running(&last_err, by_name(cli.as_ref())) => {
                    break Ok(NO_SERVER.into());
                }
                Some(ChannelMsg::Close) | None => {
                    let mut reason = String::from("the remote command ended");
                    if let Some(code) = exit.filter(|c| *c != 0) {
                        reason.push_str(&format!(" with status {code}"));
                    }
                    if let Some(line) = last_err.lines().map(str::trim).rfind(|line| !line.is_empty()) {
                        reason.push_str(&format!(": {line}"));
                    }
                    break Ok(reason);
                }
                Some(_) => {}
            },
        }
    };
    sender.abort();
    if let Some((dialed, target, started)) = quic.as_ref() {
        let how = match (let_go, probed_gone) {
            (true, _) if unanswered => crate::quic::Ended::Unanswered,
            (true, _) => crate::quic::Ended::LetGo,
            (false, true) => crate::quic::Ended::Probed,
            (false, false) => crate::quic::Ended::Lost,
        };
        crate::quic::ended(target, dialed, *started, answered, how);
    }
    // The session goes with the writer; beside QUIC, with QUIC.
    if writer_ended || over_quic {
        if let Some(session) = side.up() {
            finish_ssh(session.disconnect(russh::Disconnect::ByApplication, "closed", "")).await;
        }
    }
    ended
}

/// The host desktop's tab icon cards (`tab_icons`), read on the session
/// beside the protocol once it is up; and whether they failed for want of
/// a session -- none, or one that did not answer.
async fn side_icons(side: &Side) -> (Result<WireCatalog>, bool) {
    let session = match side.session().await {
        Ok(session) => session,
        Err(err) => return (Err(err), true),
    };
    let read = async {
        let cli = side.commands(&session).await?;
        tab_icons(&session, cli).await
    }.await;
    side.came_to(&session, &read);
    let wanting = read.as_ref().is_err_and(timed_out);
    (read, wanting)
}

#[cfg(test)]
mod chat_tests {
    use super::*;

    #[test]
    fn chat_lines_split_anywhere_and_release_their_storage() {
        let input = "hello\r\n\n \n界🙂  \nthird\npartial".as_bytes();
        for at in 0..=input.len() {
            let mut reader = ChatLines::default();
            let mut lines = Vec::new();
            reader.feed(&input[..at], |line| lines.push(line));
            reader.feed(&input[at..], |line| lines.push(line));
            assert_eq!(lines, ["hello", "界🙂", "third"]);
            reader.feed(b" end\n", |line| lines.push(line));
            assert_eq!(lines.last().unwrap(), "partial end");
            assert_eq!(reader.partial.capacity(), 0);
        }
    }

    #[test]
    fn oversized_chat_lines_cannot_deliver_their_tail_as_a_new_event() {
        let mut reader = ChatLines::default();
        let mut sizes = Vec::new();
        let chunk = vec![b'x'; CHAT_LINE / 32];
        for end in [b"\n".as_slice(), b"x\n", b"x"] {
            for _ in 0..32 {
                reader.feed(&chunk, |_| panic!("incomplete line"));
            }
            reader.feed(end, |line| sizes.push(line.len()));
            assert_eq!(reader.partial.capacity(), 0);
        }
        reader.feed(b"tail\nok\n", |line| sizes.push(line.len()));
        assert_eq!(sizes, [CHAT_LINE, 2]);
    }

    #[test]
    fn an_older_cli_is_told_by_what_clap_says() {
        let err = "error: unrecognized subcommand 'chat'\n\nUsage: thinkterm cli agent <COMMAND>\n\nFor more information, try '--help'.\n";
        let (missing, said) = chat_ended(Some(2), err);
        assert!(missing);
        assert_eq!(said.as_deref(), Some("error: unrecognized subcommand 'chat'"));
        let (missing, said) = chat_ended(Some(1), "something broke\n");
        assert!(!missing);
        assert_eq!(said.as_deref(), Some("something broke"));
        assert_eq!(chat_ended(None, ""), (false, None));
        // PowerShell hands on a 1 for whatever a program ended with.
        assert!(chat_ended(Some(1), err).0);
        assert!(!chat_ended(Some(0), err).0);
        // One for Windows from before it had a bridge there.
        let err = "12:34:56.789  ERROR  thinkterm > agent chat is not available on this system; terminating\r\n";
        assert!(chat_ended(Some(1), err).0);
    }

    #[test]
    fn the_chat_runs_where_the_proxy_does() {
        assert_eq!(
            chat_command(Some(&Cli::At("/opt/tt/thinkterm".into())), "", 3),
            "exec '/opt/tt/thinkterm' cli --prefer-mux agent chat --pane 3"
        );
        assert_eq!(
            chat_command(Some(&Cli::Named), "", 3),
            "thinkterm cli --prefer-mux --no-auto-start agent chat --pane 3"
        );
        assert_eq!(
            chat_command(None, "thinkterm cli --unix-socket /run/me/mux2 proxy", 4),
            "thinkterm cli --unix-socket /run/me/mux2 agent chat --pane 4"
        );
        assert!(chat_command(None, "/usr/local/bin/my-wrapper", 5).contains("agent chat --pane 5"));
        assert!(chat_command(None, "/usr/local/bin/my-wrapper", 5).starts_with("exec \"${SHELL"));
    }
}

#[cfg(test)]
mod host_key_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn credentials_from_a_key_editor_are_not_passwords() {
        for kind in ["OPENSSH ", "RSA ", "EC ", "ENCRYPTED ", ""] {
            let header = format!("  -----BEGIN {kind}PRIVATE KEY-----\r\n");
            let err = check_password(&header).unwrap_err();
            assert!(!err.to_string().contains("PRIVATE KEY"));
        }
        assert!(check_password("example").is_ok());
    }

    struct PasswordServer(Arc<AtomicUsize>);
    impl russh::server::Handler for PasswordServer {
        type Error = anyhow::Error;
        async fn auth_password(&mut self, _: &str, password: &str) -> Result<russh::server::Auth> {
            assert_eq!(password, "test-secret");
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(russh::server::Auth::Accept)
        }
    }

    fn system() -> (String, Arc<russh::server::Config>) {
        let key = russh::keys::PrivateKey::random(
            &mut crate::SysRng(ring::rand::SystemRandom::new()),
            russh::keys::Algorithm::Ed25519,
        )
        .unwrap();
        let fingerprint = key.public_key().fingerprint(HashAlg::Sha256).to_string();
        let config = Arc::new(russh::server::Config {
            keys: vec![key],
            auth_rejection_time: Duration::ZERO,
            auth_rejection_time_initial: Some(Duration::ZERO),
            ..Default::default()
        });
        (fingerprint, config)
    }

    /// A server with a key of its own, on a port of its own, that takes
    /// one connection: its key's fingerprint, its port, and how many
    /// logins it took.
    async fn one_server() -> (String, u16, Arc<AtomicUsize>) {
        let (fingerprint, config) = system();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let count = Arc::new(AtomicUsize::new(0));
        let server_count = count.clone();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            if let Ok(session) = russh::server::run_stream(config, stream, PasswordServer(server_count)).await {
                let _ = session.await;
            }
        });
        (fingerprint, port, count)
    }

    #[tokio::test]
    async fn an_other_address_carries_the_connection_and_another_machine_is_passed_over() {
        let (host_print, host_port, host_logins) = one_server().await;
        let (_, elsewhere_port, elsewhere_logins) = one_server().await;
        // The host's own address answers nothing.
        let closed = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let others = vec![format!("127.0.0.1:{elsewhere_port}, 127.0.0.1:{host_port}")];
        let (_sender, receiver) = unbounded_channel();
        let events = std::cell::RefCell::new(Vec::new());
        let params = SshParams {
            request_id: "others".into(),
            host: "127.0.0.1".into(),
            port: closed,
            other_addresses: others.clone(),
            user: "test".into(),
            auth: Auth::Password("test-secret".into()),
            known_host: Some(host_print),
            remote_command: "test".into(),
            keepalive_secs: 0,
            jump: None,
            quic: false,
            quic_tailnet: false,
        };
        // The server refuses a session after the login.
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            run(params, receiver, &|event| events.borrow_mut().push(event)),
        )
        .await
        .expect("the dial ends within the test deadline");
        assert!(result.is_err());
        assert_eq!(host_logins.load(Ordering::SeqCst), 1, "the host's own key let the login through");
        assert_eq!(elsewhere_logins.load(Ordering::SeqCst), 0, "another machine never sees the password");
        assert!(!events.borrow().iter().any(|event| matches!(
            event, Net::HostKeyRequired { .. } | Net::HostKeyChanged(_)
        )));
        // The address that got through goes first next time.
        assert_eq!(
            addresses::candidates("127.0.0.1", closed, "", &others)[0],
            ("127.0.0.1".to_string(), host_port)
        );
    }

    /// A port that takes a connection and closes it at once, before any
    /// ssh is said: no ssh server.
    async fn no_ssh_there() -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                drop(stream);
            }
        });
        port
    }

    #[tokio::test]
    async fn an_address_without_ssh_passes_to_the_next() {
        let (host_print, host_port, host_logins) = one_server().await;
        // The host's own answers, but not with ssh; the other one is it.
        let own = no_ssh_there().await;
        let (_sender, receiver) = unbounded_channel();
        let params = SshParams {
            request_id: "no-ssh".into(),
            host: "127.0.0.1".into(),
            port: own,
            other_addresses: vec![format!("127.0.0.1:{host_port}")],
            user: "test".into(),
            auth: Auth::Password("test-secret".into()),
            known_host: Some(host_print),
            remote_command: "test".into(),
            keepalive_secs: 0,
            jump: None,
            quic: false,
            quic_tailnet: false,
        };
        let result = tokio::time::timeout(Duration::from_secs(5), run(params, receiver, &|_| {}))
            .await
            .expect("the dial ends within the test deadline");
        assert!(result.is_err(), "the server refuses a session after the login");
        assert_eq!(host_logins.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_first_key_shown_at_an_other_address_says_where() {
        let (print, port, logins) = one_server().await;
        let closed = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let (_sender, receiver) = unbounded_channel();
        let events = std::cell::RefCell::new(Vec::new());
        let params = SshParams {
            request_id: "first".into(),
            host: "127.0.0.1".into(),
            port: closed,
            other_addresses: vec![format!("127.0.0.1:{port}")],
            user: "test".into(),
            auth: Auth::Password("test-secret".into()),
            known_host: None,
            remote_command: "test".into(),
            keepalive_secs: 0,
            jump: None,
            quic: false,
            quic_tailnet: false,
        };
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            run(params, receiver, &|event| events.borrow_mut().push(event)),
        )
        .await
        .expect("the dial ends within the test deadline");
        assert!(result.is_err());
        assert_eq!(logins.load(Ordering::SeqCst), 0, "nothing is sent before the key is approved");
        let asked: Vec<_> = events
            .borrow()
            .iter()
            .filter_map(|event| match event {
                Net::HostKeyRequired { fingerprint, address, .. } => Some((fingerprint.clone(), address.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(asked, vec![(print, Some(format!("127.0.0.1:{port}")))]);
    }

    #[tokio::test]
    async fn no_address_answering_says_each_ones_failure() {
        // Both held until both are known: one let go first could be given again.
        let (own, other) = {
            let first = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let second = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            (first.local_addr().unwrap().port(), second.local_addr().unwrap().port())
        };
        let (_sender, receiver) = unbounded_channel();
        let params = SshParams {
            request_id: "none".into(),
            host: "127.0.0.1".into(),
            port: own,
            other_addresses: vec![format!("127.0.0.1:{other}")],
            user: "test".into(),
            auth: Auth::Password("test-secret".into()),
            known_host: None,
            remote_command: "test".into(),
            keepalive_secs: 0,
            jump: None,
            quic: false,
            quic_tailnet: false,
        };
        let err = format!("{:#}", run(params, receiver, &|_| {}).await.unwrap_err());
        assert!(err.starts_with("none of the host's addresses answered: "), "{err}");
        // The host's own is written without its port, as the host is.
        assert!(err.contains("answered: 127.0.0.1: ") && err.contains(&format!("; 127.0.0.1:{other}: ")), "{err}");
    }

    #[tokio::test]
    async fn unknown_and_changed_keys_never_receive_credentials() {
        // A dual-boot host keeps the same address, port and login as the
        // running system changes. Switching back must check the first pin
        // again, even after a successful login to the second system.
        let listener = Arc::new(tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap());
        let port = listener.local_addr().unwrap().port();
        let (first, a) = system();
        let (second, b) = system();
        let invalid = "SHA256:wrong".to_owned();
        for (config, fingerprint, known_host, expected_auth) in [
            (&a, &first, None, 0),
            (&a, &first, Some(&invalid), 0),
            (&a, &first, Some(&first), 1),
            (&b, &second, Some(&first), 0),
            (&b, &second, Some(&second), 1),
            (&a, &first, Some(&second), 0),
            (&a, &first, Some(&first), 1),
        ] {
            let listener = Arc::clone(&listener);
            let expected_challenge = known_host.is_none();
            let count = Arc::new(AtomicUsize::new(0));
            let server_count = count.clone();
            let server_config = Arc::clone(config);
            let server = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.unwrap();
                if let Ok(session) =
                    russh::server::run_stream(server_config, stream, PasswordServer(server_count))
                        .await
                {
                    let _ = session.await;
                }
            });
            let (_sender, receiver) = unbounded_channel();
            let events = std::cell::RefCell::new(Vec::new());
            let expected_change = known_host.filter(|pin| *pin != fingerprint);
            let params = SshParams {
                request_id: "attempt-42".into(),
                host: "127.0.0.1".into(),
                port,
                user: "test".into(),
                auth: Auth::Password("test-secret".into()),
                known_host: known_host.cloned(),
                remote_command: "test".into(),
                keepalive_secs: 0,
                jump: None,
                other_addresses: Vec::new(),
                quic: false,
                quic_tailnet: false,
            };
            // The server intentionally refuses opening a session after auth.
            let result = tokio::time::timeout(
                Duration::from_secs(3),
                run(params, receiver, &|event| events.borrow_mut().push(event)),
            )
            .await;
            let err = result.expect("transport completes within the test deadline").unwrap_err();
            let events = events.into_inner();
            let changes: Vec<_> = events.iter().filter_map(|event| match event {
                Net::HostKeyChanged(change) => Some(change),
                _ => None,
            }).collect();
            assert_eq!(changes.len(), usize::from(expected_change.is_some()));
            if let Some(expected) = expected_change {
                let change = changes[0];
                assert_eq!(change.request_id, "attempt-42");
                assert!(!change.jump);
                assert!(change.expected == *expected && change.fingerprint == *fingerprint);
                assert!(key_refused(&err) && fails_again(&err));
                let diagnostic = format!("{err:#} {change:?}");
                assert!(!diagnostic.contains("SHA256:"));
            }
            assert_eq!(count.load(Ordering::SeqCst), expected_auth);
            let challenges: Vec<_> = events
                .iter()
                .filter_map(|event| match event {
                    Net::HostKeyRequired {
                        request_id,
                        fingerprint,
                        jump,
                        address,
                    } => {
                        assert!(!jump, "a host reached directly has no jump host to ask about");
                        assert_eq!(*address, None, "the host's own address showed the key");
                        Some((request_id.clone(), fingerprint.clone()))
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(
                challenges,
                if expected_challenge {
                    vec![("attempt-42".into(), fingerprint.clone())]
                } else {
                    vec![]
                }
            );
            server.abort();
            let _ = server.await;
        }
    }
}

#[cfg(test)]
mod jump_tests {
    use super::*;
    use russh::server::{Auth as Answer, ChannelOpenHandle, Msg, Session};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The jump host: lets `jumper` in with its password, and carries a
    /// direct-tcpip channel to wherever it is asked to go.
    struct JumpServer {
        logins: Arc<AtomicUsize>,
        asked: Arc<Mutex<Vec<(String, u32)>>>,
    }
    impl russh::server::Handler for JumpServer {
        type Error = anyhow::Error;
        async fn auth_password(&mut self, user: &str, password: &str) -> Result<Answer> {
            if user != "jumper" || password != "jump-secret" {
                return Ok(Answer::reject());
            }
            self.logins.fetch_add(1, Ordering::SeqCst);
            Ok(Answer::Accept)
        }
        async fn channel_open_direct_tcpip(
            &mut self,
            channel: russh::Channel<Msg>,
            host: &str,
            port: u32,
            _: &str,
            _: u32,
            reply: ChannelOpenHandle,
            _: &mut Session,
        ) -> Result<()> {
            self.asked.lock().unwrap().push((host.to_string(), port));
            match tokio::net::TcpStream::connect((host, port as u16)).await {
                Ok(mut tcp) => {
                    reply.accept().await;
                    tokio::spawn(async move {
                        let mut stream = channel.into_stream();
                        let _ = tokio::io::copy_bidirectional(&mut stream, &mut tcp).await;
                    });
                }
                Err(_) => reply.reject(russh::ChannelOpenFailure::ConnectFailed).await,
            }
            Ok(())
        }
    }

    /// The host behind it: lets `test` in with its own password, and answers
    /// the terminal's command with a line before ending it.
    struct TargetServer(Arc<AtomicUsize>);
    impl russh::server::Handler for TargetServer {
        type Error = anyhow::Error;
        async fn auth_password(&mut self, user: &str, password: &str) -> Result<Answer> {
            if user != "test" || password != "target-secret" {
                return Ok(Answer::reject());
            }
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Answer::Accept)
        }
        async fn channel_open_session(
            &mut self,
            _: russh::Channel<Msg>,
            reply: ChannelOpenHandle,
            _: &mut Session,
        ) -> Result<()> {
            reply.accept().await;
            Ok(())
        }
        async fn exec_request(&mut self, channel: russh::ChannelId, command: &[u8], session: &mut Session) -> Result<()> {
            session.channel_success(channel)?;
            if command == b"the terminal" {
                session.data(channel, &b"through the jump host\n"[..])?;
                session.exit_status_request(channel, 0)?;
            }
            session.eof(channel)?;
            session.close(channel)?;
            Ok(())
        }
    }

    pub(super) fn new_key() -> (russh::keys::PrivateKey, String) {
        let key = russh::keys::PrivateKey::random(
            &mut crate::SysRng(ring::rand::SystemRandom::new()),
            russh::keys::Algorithm::Ed25519,
        )
        .unwrap();
        let fingerprint = key.public_key().fingerprint(HashAlg::Sha256).to_string();
        (key, fingerprint)
    }

    /// A server on a port of its own for as long as the test runs, taking
    /// every connection that comes.
    pub(super) async fn serve<H: russh::server::Handler + Send + 'static>(
        key: russh::keys::PrivateKey,
        handler: impl Fn() -> H + Send + 'static,
    ) -> u16 {
        let config = Arc::new(russh::server::Config {
            keys: vec![key],
            auth_rejection_time: Duration::ZERO,
            auth_rejection_time_initial: Some(Duration::ZERO),
            ..Default::default()
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (config, handler) = (Arc::clone(&config), handler());
                tokio::spawn(async move {
                    if let Ok(session) = russh::server::run_stream(config, stream, handler).await {
                        let _ = session.await;
                    }
                });
            }
        });
        port
    }

    /// A port nothing listens on.
    async fn closed_port() -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    }

    struct Attempt {
        result: Result<String>,
        /// Each `HostKeyRequired`: its fingerprint, and whether it was the
        /// jump host's.
        asked: Vec<(String, bool)>,
        changed: Vec<HostKeyChange>,
        connected: bool,
        data: Vec<u8>,
    }

    async fn attempt(target_port: u16, target_pin: Option<&str>, jump: JumpParams) -> Attempt {
        let (_sender, receiver) = unbounded_channel();
        let events = std::cell::RefCell::new(Vec::new());
        let params = SshParams {
            request_id: "through".into(),
            host: "127.0.0.1".into(),
            port: target_port,
            user: "test".into(),
            auth: Auth::Password("target-secret".into()),
            known_host: target_pin.map(str::to_string),
            remote_command: "the terminal".into(),
            keepalive_secs: 0,
            jump: Some(jump),
            other_addresses: Vec::new(),
            quic: false,
            quic_tailnet: false,
        };
        let result = tokio::time::timeout(
            Duration::from_secs(10),
            run(params, receiver, &|event| events.borrow_mut().push(event)),
        )
        .await
        .expect("the attempt ends within the test's deadline");
        let events = events.into_inner();
        Attempt {
            result,
            asked: events
                .iter()
                .filter_map(|event| match event {
                    Net::HostKeyRequired { request_id, fingerprint, jump, .. } => {
                        assert_eq!(request_id, "through");
                        Some((fingerprint.clone(), *jump))
                    }
                    _ => None,
                })
                .collect(),
            connected: events.iter().any(|event| matches!(event, Net::Connected { .. })),
            data: events
                .iter()
                .filter_map(|event| match event {
                    Net::Data(data) => Some(data.clone()),
                    _ => None,
                })
                .flatten()
                .collect(),
            changed: events.into_iter().filter_map(|event| match event {
                Net::HostKeyChanged(change) => Some(change),
                _ => None,
            }).collect(),
        }
    }

    #[tokio::test]
    async fn a_host_is_reached_through_its_jump_host_each_key_approved_on_its_own() {
        let (jump_key, jump_print) = new_key();
        let (target_key, target_print) = new_key();
        let (jump_logins, asked_to) = (Arc::new(AtomicUsize::new(0)), Arc::new(Mutex::new(Vec::new())));
        let target_logins = Arc::new(AtomicUsize::new(0));
        let jump_port = {
            let (logins, asked) = (Arc::clone(&jump_logins), Arc::clone(&asked_to));
            serve(jump_key, move || JumpServer {
                logins: Arc::clone(&logins),
                asked: Arc::clone(&asked),
            })
            .await
        };
        let target_port = {
            let logins = Arc::clone(&target_logins);
            serve(target_key, move || TargetServer(Arc::clone(&logins))).await
        };
        let jump = |pin: Option<&str>, password: &str| JumpParams {
            host: "127.0.0.1".into(),
            port: jump_port,
            user: "jumper".into(),
            auth: Auth::Password(password.into()),
            known_host: pin.map(str::to_string),
            other_addresses: Vec::new(),
        };

        // The jump host's key comes first, and nothing is sent to it -- or
        // through it -- before it is approved.
        let first = attempt(target_port, None, jump(None, "jump-secret")).await;
        assert!(first.result.is_err());
        assert_eq!(first.asked, vec![(jump_print.clone(), true)]);
        assert_eq!(jump_logins.load(Ordering::SeqCst), 0);
        assert!(asked_to.lock().unwrap().is_empty());

        // Its key pinned, the host's own is asked about, as one reached
        // directly: seen end to end, through the tunnel.
        let second = attempt(target_port, None, jump(Some(&jump_print), "jump-secret")).await;
        assert!(second.result.is_err());
        assert_eq!(second.asked, vec![(target_print.clone(), false)]);
        assert_eq!(jump_logins.load(Ordering::SeqCst), 1);
        assert_eq!(*asked_to.lock().unwrap(), vec![("127.0.0.1".to_string(), u32::from(target_port))]);
        assert_eq!(target_logins.load(Ordering::SeqCst), 0);

        // Both pinned: signed in to each with its own login, and the
        // terminal's command answers through the jump host.
        let third = attempt(target_port, Some(&target_print), jump(Some(&jump_print), "jump-secret")).await;
        assert_eq!(third.result.unwrap(), "the remote command ended");
        assert!(third.asked.is_empty());
        assert!(third.connected);
        assert_eq!(third.data, b"through the jump host\n");
        assert_eq!(target_logins.load(Ordering::SeqCst), 1);

        // A jump host whose key changed is never signed in to.
        let logins = jump_logins.load(Ordering::SeqCst);
        let changed = attempt(target_port, Some(&target_print), jump(Some(&target_print), "jump-secret")).await;
        let err = format!("{:#}", changed.result.unwrap_err());
        assert!(err.contains("the host's key changed"), "{err}");
        assert!(changed.asked.is_empty());
        assert_eq!(changed.changed.len(), 1);
        let change = &changed.changed[0];
        assert!(change.jump && change.expected == target_print && change.fingerprint == jump_print);
        assert!(!err.contains("SHA256:"));
        assert_eq!(jump_logins.load(Ordering::SeqCst), logins);

        // A changed target behind the same jump host belongs to the target.
        let changed = attempt(target_port, Some(&jump_print), jump(Some(&jump_print), "jump-secret")).await;
        assert!(changed.result.is_err() && changed.asked.is_empty());
        assert_eq!(changed.changed.len(), 1);
        let change = &changed.changed[0];
        assert!(!change.jump && change.expected == jump_print && change.fingerprint == target_print);
        assert_eq!(target_logins.load(Ordering::SeqCst), 1);

        // A jump host that turns the login down: said so, and the host is
        // never asked for.
        let reached = asked_to.lock().unwrap().len();
        let refused = attempt(target_port, Some(&target_print), jump(Some(&jump_print), "wrong")).await;
        let err = format!("{:#}", refused.result.unwrap_err());
        assert!(err.contains("the jump host refused the login for jumper"), "{err}");
        assert_eq!(asked_to.lock().unwrap().len(), reached);

        // Its key that cannot be read is said to be its own, not the host's.
        let unreadable = JumpParams {
            auth: Auth::KeyPem {
                pem: "not a key".into(),
                passphrase: None,
            },
            ..jump(Some(&jump_print), "")
        };
        let unread = attempt(target_port, Some(&target_print), unreadable).await;
        let err = format!("{:#}", unread.result.unwrap_err());
        assert!(err.starts_with("signing in to the jump host: reading"), "{err}");
        assert_eq!(asked_to.lock().unwrap().len(), reached);

        // A host the jump host cannot reach.
        let nowhere = closed_port().await;
        let unreachable = attempt(nowhere, Some(&target_print), jump(Some(&jump_print), "jump-secret")).await;
        let err = format!("{:#}", unreachable.result.unwrap_err());
        assert!(err.contains("opening the way through the jump host"), "{err}");
        assert!(!unreachable.connected);
    }
}

#[cfg(test)]
mod upload_tests {
    use super::*;

    #[test]
    fn an_upload_s_name_is_safe_to_leave_on_a_host() {
        assert_eq!(upload_name("Pasted 2026-01-02 at 03.04.05.png"), "Pasted 2026-01-02 at 03.04.05.png");
        assert_eq!(upload_name("/private/var/tmp/a b.txt"), "a b.txt");
        assert_eq!(upload_name("..\\..\\evil"), "evil");
        assert_eq!(upload_name(".hidden"), "hidden");
        assert_eq!(upload_name("line\nbreak"), "linebreak");
        assert_eq!(upload_name("  "), "file");
        assert_eq!(upload_name("../"), "file");
        // Whatever the name, the command is one shell word for the script
        // and one for the name.
        let command = upload_command(None, "it's (1).png", 42, false);
        assert!(
            command.starts_with("/bin/sh -c '") && command.ends_with(r"sh 'it'\''s (1).png' 42"),
            "{command}"
        );
        assert_eq!(
            command,
            upload_command(Some(&Cli::At("/opt/thinkterm".into())), "it's (1).png", 42, false)
        );
        // A Windows computer is given both in words its shells leave alone.
        assert_eq!(
            upload_command(Some(&Cli::Named), "a&b.png", 42, false),
            "thinkterm host upload --name 6126622e706e67 --size 42"
        );
        assert_eq!(
            remove_command(Some(&Cli::Named), r"C:\a b"),
            "thinkterm host upload-remove 433a5c612062"
        );
        assert_eq!(
            remove_command(None, "/home/user/it's"),
            r"rm -f -- '/home/user/it'\''s'"
        );
    }

    #[cfg(unix)]
    #[test]
    fn discard_checks_the_draft_and_never_follows_a_link() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join(UPLOADS);
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("café it's $HOME (1) !.png");
        let outside = home.path().join("outside");
        let receipt = |path: &std::path::Path| {
            let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
            hash.update(b"draft");
            DraftFile::new(path.to_str().unwrap(), hash, false)
        };
        let discard = |path| {
            let result = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(receipt(path).command().unwrap())
                .env("HOME", home.path())
                .output().unwrap();
            result.status.success() && result.stdout == b"thinkterm-discarded\n"
        };
        std::fs::write(&outside, b"draft").unwrap();
        assert!(!discard(&outside));
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        assert!(!discard(&path));
        assert!(path.is_symlink());
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, b"other").unwrap();
        assert!(!discard(&path));
        assert_eq!(std::fs::read(&path).unwrap(), b"other");
        std::fs::write(&path, b"draft").unwrap();
        assert!(discard(&path));
        assert!(!path.exists());
        assert!(discard(&path));
        assert!(outside.exists());
    }

    #[cfg(unix)]
    #[test]
    fn inaccessible_uploads_do_not_confirm_removal() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join(UPLOADS);
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("photo");
        std::fs::write(&path, b"draft").unwrap();
        let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
        hash.update(b"draft");
        let command = DraftFile::new(path.to_str().unwrap(), hash, false)
            .command()
            .unwrap();
        let run = || {
            std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(&command)
                .env("HOME", home.path())
                .output()
                .unwrap()
        };
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o600)).unwrap();
        // A privileged test runner can still search this directory.
        let result = path.try_exists().is_err().then(run);
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
        if let Some(output) = result {
            assert!(!output.status.success() && output.stdout.is_empty());
        }
        assert_eq!(std::fs::read(&path).unwrap(), b"draft");
        std::fs::rename(&folder, home.path().join("moved")).unwrap();
        std::fs::write(&folder, b"not a directory").unwrap();
        let output = run();
        assert!(!output.status.success() && output.stdout.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn replacing_the_draft_between_the_last_check_and_move_keeps_the_replacement() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join(UPLOADS);
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("photo");
        std::fs::write(&path, b"draft").unwrap();
        let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
        hash.update(b"draft");
        let receipt = DraftFile::new(path.to_str().unwrap(), hash, false);
        let tool = home.path().join("mv");
        std::fs::write(
            &tool,
            concat!(
                "#!/bin/sh\n",
                "/bin/mv \"$1\" \"$1.old\" && printf new > \"$1\" && /bin/mv \"$1\" \"$2\"\n",
            ),
        )
        .unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700)).unwrap();
        let result = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(receipt.command().unwrap())
            .env("HOME", home.path())
            .env("PATH", format!("{}:/usr/bin:/bin", home.path().display()))
            .output()
            .unwrap();
        assert!(!result.status.success() && result.stdout.is_empty());
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(std::fs::read(folder.join("photo.old")).unwrap(), b"draft");
    }

    #[cfg(unix)]
    #[test]
    fn a_draft_replaced_during_the_checksum_is_kept() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join(UPLOADS);
        std::fs::create_dir(&folder).unwrap();
        let path = folder.join("file");
        std::fs::write(&path, b"draft").unwrap();
        let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
        hash.update(b"draft");
        let receipt = DraftFile::new(path.to_str().unwrap(), hash, false);
        let tool = home.path().join("sha256sum");
        std::fs::write(&tool, format!(
            "#!/bin/sh\nmv \"$FILE\" \"$FILE.old\" && echo other > \"$FILE\" && echo '{}  -'\n",
            receipt.digest,
        )).unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700)).unwrap();
        let run = |command: &str| std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(command)
            .env("HOME", home.path())
            .env("FILE", &path)
            .env("PATH", format!("{}:/usr/bin:/bin", home.path().display()))
            .output().unwrap();
        let command = receipt.command().unwrap();
        assert!(!run(&command).status.success());
        assert_eq!(std::fs::read(&path).unwrap(), b"other\n");

        // Exercise the no-procfs branch on Linux too. Model BSD stat's
        // implicit fstat(stdin) with GNU stat on the inherited descriptor.
        #[cfg(target_os = "linux")]
        {
            let command = command.replace("/proc/self/fd", "/no-proc-here");
            let stat = home.path().join("stat");
            std::fs::write(&stat, concat!(
                "#!/bin/sh\n",
                "[ \"$1\" = -f ] && [ \"$2\" = '%d:%i' ] || exit 1\n",
                "exec /usr/bin/stat -L -c '%d:%i' \"${3:-/proc/self/fd/0}\"\n",
            )).unwrap();
            std::fs::set_permissions(&stat, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::write(&path, b"draft").unwrap();
            assert!(!run(&command).status.success());
            assert_eq!(std::fs::read(&path).unwrap(), b"other\n");
            std::fs::remove_file(&tool).unwrap();
            std::fs::write(&path, b"draft").unwrap();
            assert!(run(&command).status.success());
            assert!(!path.exists());
            std::fs::write(&path, b"draft").unwrap();
            std::fs::write(&stat, "#!/bin/sh\nexit 1\n").unwrap();
            assert!(!run(&command).status.success());
            assert_eq!(std::fs::read(&path).unwrap(), b"draft");
        }
    }

    #[test]
    fn drafts_never_reuse_an_earlier_uploads_name() {
        for windows in [false, true] {
            for name in ["photo.png", &format!("{}.png", "€".repeat(300))] {
                let first = draft_name(name, windows).unwrap();
                let second = draft_name(name, windows).unwrap();
                assert_ne!(first, second);
                assert_eq!(first, thinkterm_proto::host::clean_name(&first, windows));
                assert!(first.ends_with(".png"));
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn removing_a_parked_draft_keeps_an_identical_later_upload() {
        let home = tempfile::tempdir().unwrap();
        let run = |command| std::process::Command::new("/bin/sh")
            .arg("-c").arg(command).env("HOME", home.path()).output().unwrap();
        let send = || {
            let name = draft_name("photo.png", false).unwrap();
            let command = upload_command(None, &name, 3, true);
            uploaded_path(&run(format!("printf abc | {command}")).stdout).unwrap()
        };
        let path = send();
        let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
        hash.update(b"abc");
        let draft = DraftFile::new(&path, hash, false);
        std::fs::remove_file(path).unwrap();
        let sent = send();
        assert!(run(draft.command().unwrap()).status.success());
        assert_eq!(std::fs::read(sent).unwrap(), b"abc");
    }

    #[test]
    fn the_host_says_where_an_upload_landed() {
        assert_eq!(
            uploaded_path(b"Welcome!\n\nthinkterm-upload /home/user/ThinkTerm_Uploads/a (1).png\n"),
            Some("/home/user/ThinkTerm_Uploads/a (1).png".to_string())
        );
        assert_eq!(uploaded_path(b"sh: cat: write error\n"), None);
        assert_eq!(uploaded_path(b"thinkterm-upload relative\n"), None);
        for path in [
            r"C:\Users\alice\ThinkTerm_Uploads\a (1).png",
            r"\\server\share\a.png",
            "D:/up/a.png",
        ] {
            assert_eq!(
                uploaded_path(format!("\r\n\nthinkterm-upload {path}\n").as_bytes()).as_deref(),
                Some(path)
            );
        }
        for path in [r"C:a.png", r"\a.png", "1:/a.png", ""] {
            assert_eq!(
                uploaded_path(format!("thinkterm-upload {path}\n").as_bytes()),
                None,
                "{path}"
            );
        }
    }

    #[test]
    fn what_went_wrong_is_the_last_the_host_said() {
        assert_eq!(went_wrong("one\n two \n\n").as_deref(), Some("two"));
        assert_eq!(went_wrong(" \n"), None);
        // An older ThinkTerm on a Windows computer, by clap's words.
        let clap = "error: unrecognized subcommand 'host'\n\nUsage: thinkterm [OPTIONS] [COMMAND]\n\nFor more information, try '--help'.\n";
        assert_eq!(
            went_wrong(clap).as_deref(),
            Some("ThinkTerm on the host is too old for this: update it there")
        );
        // The end is what is kept, whole characters of it.
        let mut kept = String::new();
        keep_end(&mut kept, "€✓".as_bytes(), 8);
        keep_end(&mut kept, b"abc", 8);
        assert_eq!(kept, "✓abc");
    }

    #[cfg(unix)]
    #[test]
    fn a_chat_attachment_is_private_even_with_a_permissive_umask() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        for draft in [true, false] {
            let command = upload_command(None, "photo.png", 3, draft);
            let result = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!("umask 022; printf abc | {command}"))
                .env("HOME", home.path())
                .output().unwrap();
            assert!(result.status.success());
            let path = uploaded_path(&result.stdout).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), b"abc");
            let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, if draft { 0o600 } else { 0o644 });
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_upload_command_keeps_both_of_two_files_with_one_name() {
        use std::io::Write as _;
        let home = tempfile::tempdir().unwrap();
        let send = |name: &str, bytes: &[u8], size: u64| {
            let mut child = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(upload_command(None, name, size, false))
                .env("HOME", home.path())
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .expect("running /bin/sh");
            child.stdin.take().unwrap().write_all(bytes).unwrap();
            let out = child.wait_with_output().unwrap();
            uploaded_path(&out.stdout)
        };
        let run = |name: &str, bytes: &[u8]| send(name, bytes, bytes.len() as u64).expect("a path");
        let dir = home.path().join(UPLOADS);
        let first = run("shot 1.png", b"one");
        assert_eq!(first, dir.join("shot 1.png").to_string_lossy());
        let second = run("shot 1.png", b"two");
        assert_eq!(second, dir.join("shot 1 (1).png").to_string_lossy());
        assert_eq!(std::fs::read(&first).unwrap(), b"one");
        assert_eq!(std::fs::read(&second).unwrap(), b"two");
        // No extension, and a quote in the name.
        assert_eq!(run("it's", b"x"), dir.join("it's").to_string_lossy());
        assert_eq!(run("it's", b"y"), dir.join("it's (1)").to_string_lossy());
        // One that came short -- given up, or cut off -- leaves nothing.
        let before = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(send("half.bin", b"12345", 10), None);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), before, "nothing of it is kept");
    }

    /// Into a folder the person chose: beside what is there, never over it,
    /// and nowhere else.
    #[cfg(unix)]
    #[test]
    fn an_upload_into_a_folder_is_left_beside_what_is_there() {
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        // A disk without hard links: what makes them fails.
        let unlinked = home.path().join("unlinked");
        std::fs::create_dir(&unlinked).unwrap();
        std::fs::write(unlinked.join("ln"), "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(unlinked.join("ln"), std::fs::Permissions::from_mode(0o700)).unwrap();
        let links = std::cell::Cell::new(true);
        let send = |folder: &std::path::Path, name: &str, bytes: &[u8], size: u64| {
            let command = upload_command_to(folder.to_str().unwrap(), name, size).unwrap();
            let tools = if links.get() { String::new() } else { format!("{}:", unlinked.display()) };
            let mut child = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!("umask 022; {command}"))
                .env("HOME", home.path())
                .env("PATH", format!("{tools}/usr/bin:/bin"))
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("running /bin/sh");
            // One that turns the folder down may not read what it is sent.
            let _ = child.stdin.take().unwrap().write_all(bytes);
            let out = child.wait_with_output().unwrap();
            uploaded_path(&out.stdout).ok_or_else(|| went_wrong(&String::from_utf8_lossy(&out.stderr)))
        };
        let run = |folder: &std::path::Path, name: &str, bytes: &[u8]| send(folder, name, bytes, bytes.len() as u64);
        let names = |folder: &std::path::Path| {
            let mut names: Vec<_> = std::fs::read_dir(folder)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        for named in ["plain", "it's $HOME `id` \"a\" (1) !", "-rf", "caf\u{e9} \u{20ac}", "group", "no links", "no links, group"] {
            links.set(!named.starts_with("no links"));
            let folder = home.path().join(named);
            std::fs::create_dir(&folder).unwrap();
            if named.ends_with("group") {
                // What is made in it goes to its group, folders so marked too.
                std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o2775)).unwrap();
            }
            std::fs::write(folder.join("a.txt"), b"theirs").unwrap();
            std::os::unix::fs::symlink("nowhere", folder.join("a (1).txt")).unwrap();
            if !links.get() {
                assert!(run(&folder, "a.txt", b"mine").is_err());
                assert_eq!(names(&folder), ["a (1).txt", "a.txt"]);
                assert_eq!(std::fs::read(folder.join("a.txt")).unwrap(), b"theirs");
                continue;
            }
            let landed = run(&folder, "a.txt", b"mine").unwrap();
            assert_eq!(landed, folder.join("a (2).txt").to_string_lossy());
            assert_eq!(std::fs::read(&landed).unwrap(), b"mine");
            assert_eq!(std::fs::read(folder.join("a.txt")).unwrap(), b"theirs");
            // What the login gives a new file, not what the way there needs.
            let mode = std::fs::metadata(&landed).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o644);
            // One that came short leaves nothing.
            assert!(send(&folder, "half", b"12345", 10).is_err());
            assert_eq!(names(&folder), ["a (1).txt", "a (2).txt", "a.txt"]);
        }
        // Not made where it is not there, nor taken for a folder where it is
        // a file.
        let gone = home.path().join("gone");
        assert_eq!(run(&gone, "a", b"x"), Err(Some("missing".into())));
        assert!(!gone.exists());
        let file = home.path().join("file");
        std::fs::write(&file, b"theirs").unwrap();
        assert_eq!(run(&file, "a", b"x"), Err(Some("missing".into())));
        assert_eq!(std::fs::read(&file).unwrap(), b"theirs");
        // Nor where the login may not write -- which root may anywhere.
        let shut = home.path().join("shut");
        std::fs::create_dir(&shut).unwrap();
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o500)).unwrap();
        if std::fs::write(shut.join("probe"), b"").is_err() {
            assert_eq!(run(&shut, "a", b"x"), Err(Some("denied".into())));
        }
        assert!(!home.path().join(UPLOADS).exists(), "and nothing goes among the uploads");
        // What no shell can be given is not tried.
        assert_eq!(upload_command_to("/a\nb", "a", 1), None);
    }

    /// In a folder others write in too, no name of theirs leads to what is
    /// sent, or it to a file of the login's: it is written under one nobody
    /// knows beforehand, and where there is none to be had, not at all.
    #[cfg(unix)]
    #[test]
    fn what_comes_into_a_shared_folder_is_written_under_a_name_nobody_knows() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let command = upload_command_to(folder.to_str().unwrap(), "a.txt", 4).unwrap();
        assert!(!command.contains("$$"), "{command}");
        let tool = home.path().join("mktemp");
        std::fs::write(&tool, "#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700)).unwrap();
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("printf mine | {command}"))
            .env("PATH", format!("{}:/usr/bin:/bin", home.path().display()))
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn an_unverifiable_upload_folder_is_reported_and_left_empty() {
        let dir = tempfile::tempdir().unwrap();
        let command = upload_command_to(dir.path().to_str().unwrap(), "not-sent", 4).unwrap();
        // Simulate an ownership-mapping share without changing real file ownership.
        assert!(command.contains("[ -O . ]"));
        let command = command.replace("[ -O . ]", "false");
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", &format!("printf mine | {command}")])
            .output().unwrap();
        assert!(!out.status.success());
        let names = std::fs::read_dir(dir.path()).unwrap().count();
        let error = went_wrong(&String::from_utf8_lossy(&out.stderr));
        assert_eq!((names, error), (0, Some("Could not verify ownership of the temporary upload folder".into())));
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_staging_directory_cannot_redirect_the_write() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("shared");
        std::fs::create_dir(&folder).unwrap();
        let tool = home.path().join("cat");
        // Replace the public name after the shell has opened its output.
        std::fs::write(&tool, concat!(
            "#!/bin/sh\nset -e\n",
            "mv \"$PWD\" \"$HOME/moved\"\n",
            "mkdir \"$PWD\"\n",
            "printf unchanged > \"$PWD/a.txt\"\n",
            "exec /bin/cat\n",
        )).unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700)).unwrap();
        let command = upload_command_to(folder.to_str().unwrap(), "a.txt", 4).unwrap();
        let out = std::process::Command::new("/bin/sh")
            .arg("-c").arg(format!("printf mine | {command}"))
            .env("HOME", home.path()).env("PATH", format!("{}:/usr/bin:/bin", home.path().display()))
            .output().unwrap();
        assert!(!out.status.success());
        assert!(!folder.join("a.txt").exists());
        let replacement = std::fs::read_dir(folder).unwrap().next().unwrap().unwrap().path();
        assert_eq!(std::fs::read(replacement.join("a.txt")).unwrap(), b"unchanged");
    }

    /// Whatever others who may write there put in its way, and whenever: it
    /// reaches no other folder of the login's.
    #[cfg(unix)]
    #[test]
    fn nothing_put_in_the_way_of_an_upload_leads_it_elsewhere() {
        use std::os::unix::fs::PermissionsExt;
        // What is done just before a tool of the script's runs, or once it
        // has made its folder, $q.
        for (what, does) in [
            ("the name, as it is let out", r#"ln) ln -sfn "$own" ../a.txt;;"#),
            ("the same without hard links", r#"ln) exit 1;; mv) [ "$1" != -f ] || ln -sfn "$own" "../$2";;"#),
            ("a link in place of its folder", r#"mktemp) rmdir "$q"; ln -s "$own" "$q";; rm) exit 1;;"#),
            ("a link waiting in its folder", r#"mktemp) ln -s "$own/kept" "$q/a.txt";;"#),
            ("links coming into it", r#"cat) for n in 1 2 3; do ln -s "$own" "a ($n).txt"; done;;"#),
        ] {
            let home = tempfile::tempdir().unwrap();
            let [shared, own, bin] = ["shared", "own", "bin"].map(|name| home.path().join(name));
            for folder in [&shared, &own, &bin] {
                std::fs::create_dir(folder).unwrap();
            }
            std::fs::write(shared.join("a.txt"), "theirs").unwrap();
            std::fs::write(own.join("kept"), "kept").unwrap();
            for tool in ["mktemp", "cat", "ln", "mv", "rm"] {
                let script = format!(
                    r#"PATH=/usr/bin:/bin; own=$HOME/own; [ {tool} != mktemp ] || q=$(mktemp "$@")
                    case {tool} in {does} esac; [ {tool} = mktemp ] && echo "$q" || exec {tool} "$@""#
                );
                std::fs::write(bin.join(tool), format!("#!/bin/sh\n{script}\n")).unwrap();
                std::fs::set_permissions(bin.join(tool), std::fs::Permissions::from_mode(0o700)).unwrap();
            }
            let command = upload_command_to(shared.to_str().unwrap(), "a.txt", 4).unwrap();
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!("printf mine | {command}"))
                .env("HOME", home.path())
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .output()
                .unwrap();
            assert_eq!(std::fs::read_dir(&own).unwrap().count(), 1, "{what}");
            assert_eq!(std::fs::read(own.join("kept")).unwrap(), b"kept", "{what}");
            if let Some(landed) = uploaded_path(&out.stdout) {
                assert_eq!(std::fs::read(landed).unwrap(), b"mine", "{what}");
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn uploads_of_one_name_ending_together_each_keep_their_own() {
        use std::io::Write as _;
        use std::process::{Command, Stdio};
        // The shells a host's /bin/sh may be, where this machine has them.
        for shell in ["/bin/sh", "/bin/dash", "/bin/bash"] {
            if !std::path::Path::new(shell).exists() {
                continue;
            }
            let home = tempfile::tempdir().unwrap();
            let command = upload_command(None, "same.txt", 2, false).replacen(
                "/bin/sh -c",
                &format!("{shell} -c"),
                1,
            );
            let mut children = Vec::new();
            let mut inputs = Vec::new();
            for i in 0..16 {
                let mut child = Command::new("/bin/sh")
                    .arg("-c")
                    .arg(&command)
                    .env("HOME", home.path())
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .spawn()
                    .expect("running the shell");
                let mut input = child.stdin.take().unwrap();
                input.write_all(format!("{i:02}").as_bytes()).unwrap();
                inputs.push(input);
                children.push((i, child));
            }
            // Every one has its bytes; their ends come all at once.
            drop(inputs);
            let mut landed = std::collections::HashSet::new();
            for (i, child) in children {
                let out = child.wait_with_output().unwrap();
                let path = uploaded_path(&out.stdout).unwrap_or_else(|| panic!("{shell}: upload {i} landed nowhere"));
                assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("{i:02}"), "{shell}: {path}");
                assert!(landed.insert(path.clone()), "{shell}: two uploads took {path}");
            }
            let kept = std::fs::read_dir(home.path().join(UPLOADS)).unwrap().count();
            assert_eq!(kept, 16, "{shell}: one file each, nothing else left");
        }
    }
}

/// Hosts whose login shell does not read what `sh` does: a Windows computer's,
/// and fish or tcsh.
#[cfg(test)]
mod other_shell_tests {
    use super::jump_tests::{new_key, serve};
    use super::*;
    use russh::server::{Auth as Answer, ChannelOpenHandle, Msg, Session};
    use russh::ChannelId;
    use std::cell::RefCell;
    use std::collections::HashSet;

    const NO_SH: &str = "'exec' is not recognized as an internal or external command,\r\noperable program or batch file.\r\n";
    const NOT_THERE: &str = "'thinkterm' is not recognized as an internal or external command,\r\noperable program or batch file.\r\n";
    const VERSION: &str = "thinkterm 20261221-010203-0a1b2c3d\r\n";

    /// What a stand-in host does with a command.
    enum Does {
        /// Prints this and ends with this status.
        Says(String, u32),
        /// Says this on stderr and ends with this status.
        Fails(String, u32),
        /// Gives back what it is sent, until it is closed.
        Echoes,
        /// Says nothing, and does not end.
        Hangs,
        /// Prints this again and again.
        Repeats(String),
    }

    fn says(out: &str) -> Does {
        Does::Says(out.into(), 0)
    }

    #[derive(Clone)]
    struct FakeHost {
        shell: fn(&str) -> Does,
        /// How many channels it allows at a time.
        room: usize,
        ran: Arc<Mutex<Vec<String>>>,
        open: HashSet<ChannelId>,
        echoing: HashSet<ChannelId>,
    }

    impl russh::server::Handler for FakeHost {
        type Error = anyhow::Error;
        async fn auth_password(&mut self, _: &str, _: &str) -> Result<Answer> {
            Ok(Answer::Accept)
        }
        async fn channel_open_session(
            &mut self,
            channel: russh::Channel<Msg>,
            reply: ChannelOpenHandle,
            _: &mut Session,
        ) -> Result<()> {
            if self.open.len() >= self.room {
                reply
                    .reject(russh::ChannelOpenFailure::ResourceShortage)
                    .await;
            } else {
                self.open.insert(channel.id());
                reply.accept().await;
            }
            Ok(())
        }
        async fn channel_close(&mut self, channel: ChannelId, _: &mut Session) -> Result<()> {
            self.open.remove(&channel);
            Ok(())
        }
        async fn exec_request(
            &mut self,
            channel: ChannelId,
            command: &[u8],
            session: &mut Session,
        ) -> Result<()> {
            let command = String::from_utf8_lossy(command).to_string();
            self.ran.lock().unwrap().push(command.clone());
            session.channel_success(channel)?;
            match (self.shell)(&command) {
                Does::Echoes => {
                    self.echoing.insert(channel);
                    return Ok(());
                }
                Does::Hangs => return Ok(()),
                Does::Repeats(out) => {
                    let handle = session.handle();
                    tokio::spawn(async move {
                        while handle.data(channel, out.clone().into_bytes()).await.is_ok() {
                            tokio::time::sleep(Duration::from_secs(1)).await;
                        }
                    });
                    return Ok(());
                }
                Does::Says(out, status) => {
                    session.data(channel, out.into_bytes())?;
                    session.exit_status_request(channel, status)?;
                }
                Does::Fails(err, status) => {
                    session.extended_data(channel, 1, err.into_bytes())?;
                    session.exit_status_request(channel, status)?;
                }
            }
            session.eof(channel)?;
            session.close(channel)?;
            self.open.remove(&channel);
            Ok(())
        }
        async fn data(
            &mut self,
            channel: ChannelId,
            data: &[u8],
            session: &mut Session,
        ) -> Result<()> {
            if self.echoing.contains(&channel) {
                session.data(channel, data.to_vec())?;
            }
            Ok(())
        }
    }

    struct Met {
        ended: Result<String>,
        told: Vec<Net>,
        ran: Vec<String>,
    }

    impl Met {
        /// Whether it said it connected, and to a Windows computer.
        fn windows(&self) -> Option<bool> {
            self.told.iter().find_map(|net| match net {
                Net::Connected { windows, .. } => Some(*windows),
                _ => None,
            })
        }
    }

    /// Connects to a host with `shell`, asks it for `asks` once connected,
    /// and lets go of it when `enough` of what came back is there.
    async fn meet(
        shell: fn(&str) -> Does,
        room: usize,
        asks: Vec<Out>,
        enough: impl Fn(&[Net]) -> bool,
    ) -> Met {
        meet_through("", shell, room, asks, enough).await
    }

    /// The same through a remote command, one set by hand where there is any.
    async fn meet_through(
        remote_command: &str,
        shell: fn(&str) -> Does,
        room: usize,
        asks: Vec<Out>,
        enough: impl Fn(&[Net]) -> bool,
    ) -> Met {
        let (key, print) = new_key();
        let ran = Arc::new(Mutex::new(Vec::new()));
        let host = FakeHost {
            shell,
            room,
            ran: Arc::clone(&ran),
            open: HashSet::new(),
            echoing: HashSet::new(),
        };
        let port = serve(key, move || host.clone()).await;
        let params = SshParams {
            request_id: "shell".into(),
            host: "127.0.0.1".into(),
            port,
            user: "test".into(),
            auth: Auth::Password("test".into()),
            known_host: Some(print),
            remote_command: remote_command.into(),
            keepalive_secs: 0,
            jump: None,
            other_addresses: Vec::new(),
            quic: false,
            quic_tailnet: false,
        };
        let (out, out_rx) = unbounded_channel();
        let (asks, told) = (RefCell::new(asks), RefCell::new(Vec::new()));
        let deliver = |net: Net| {
            if matches!(net, Net::Connected { .. }) {
                asks.borrow_mut()
                    .drain(..)
                    .for_each(|ask| out.send(ask).unwrap());
            }
            told.borrow_mut().push(net);
            if enough(&told.borrow()) {
                let _ = out.send(Out::Close);
            }
        };
        let ended = tokio::time::timeout(Duration::from_secs(20), run(params, out_rx, &deliver))
            .await
            .expect("it ends in time");
        let ran = ran.lock().unwrap().clone();
        Met {
            ended,
            told: told.into_inner(),
            ran,
        }
    }

    /// cmd on a Windows computer that has ThinkTerm: it knows one plain
    /// command, and of `sh`'s words not the first.
    fn windows(command: &str) -> Does {
        let Some(args) = command.strip_prefix("thinkterm ") else {
            return Does::Fails(NO_SH.into(), 1);
        };
        match args {
            "--version" => says(VERSION),
            args if args.ends_with(" proxy") || args.contains(" agent chat ") => Does::Echoes,
            "host tab-icons" => says("\nthinkterm-tab-icons\n\nthinkterm-tab-icons-end\n"),
            args if args.starts_with("host upload ") => {
                let name = thinkterm_proto::host::unword(args.split_whitespace().nth(3).unwrap()).unwrap();
                let landed = if name.starts_with("tt-") { name.as_str() } else { "a.png" };
                says(&format!("\nthinkterm-upload C:\\Users\\user\\ThinkTerm_Uploads\\{landed}\n"))
            }
            args if args.starts_with("host stats ") => says("@windows\n@t\n@e\n"),
            _ => Does::Fails("error: unexpected argument\n".into(), 2),
        }
    }

    #[tokio::test]
    async fn a_windows_computer_is_asked_everything_in_plain_words() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "x").unwrap();
        let asks = vec![
            Out::Bytes(b"to the server".to_vec(), Default::default()),
            Out::Upload {
                draft: false,
                id: 1,
                name: "a b.png".into(),
                path: file.path().display().to_string(),
            },
            Out::ChatOpen {
                pane: 3,
                generation: 1,
            },
            Out::ChatLine {
                generation: 1,
                line: "hello".into(),
            },
            Out::MonitorOpen {
                generation: 1,
                watch: Watch::Stats { interval: 5 },
            },
        ];
        let met = meet(windows, 10, asks, |told| {
            let seen = |of: fn(&Net) -> bool| told.iter().any(of);
            seen(|net| matches!(net, Net::Data(data) if data == b"to the server"))
                && seen(|net| matches!(net, Net::TabIcons(Ok(_))))
                && seen(|net| matches!(net, Net::Uploaded { .. }))
                && seen(|net| matches!(net, Net::ChatLine { line, .. } if line == "hello"))
                && seen(|net| matches!(net, Net::MonitorLines { .. }))
        })
        .await;
        assert_eq!(met.ended.unwrap(), "closed by the client");
        assert_eq!(
            met.told
                .iter()
                .filter(|net| matches!(net, Net::Connected { windows: true, .. }))
                .count(),
            1
        );
        assert!(met
            .told
            .iter()
            .any(|net| matches!(net, Net::Uploaded { result: Ok(path), draft: None, .. }
            if path == r"C:\Users\user\ThinkTerm_Uploads\a.png")));
        // Asked what it is in `sh`'s words, and then nothing but plain ones.
        assert_eq!(met.ran[0], cli::ask_login_shell());
        let mut second = met.ran[1..3].to_vec();
        second.sort();
        assert_eq!(second, [cli::ask_sh(), cli::ASK_BY_NAME.to_string()]);
        let mut rest = met.ran[3..].to_vec();
        rest.sort();
        rest.dedup();
        assert_eq!(
            rest,
            [
                "thinkterm cli --prefer-mux --no-auto-start agent chat --pane 3",
                "thinkterm cli --prefer-mux --no-auto-start proxy",
                "thinkterm host stats --interval 5 --samples 12",
                "thinkterm host tab-icons",
                "thinkterm host upload --name 6120622e706e67 --size 1",
            ]
        );
    }

    /// Its ThinkTerm knows only the uploads folder: a file for another is not
    /// sent at all, and does not land among the uploads instead.
    #[tokio::test]
    async fn a_windows_computer_is_sent_nothing_for_a_folder() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "x").unwrap();
        let ask = Out::UploadTo {
            id: 1,
            name: "a.png".into(),
            path: file.path().display().to_string(),
            folder: "C:/work".into(),
        };
        let met = meet(windows, 10, vec![ask], |told| {
            told.iter().any(|net| matches!(net, Net::Uploaded { .. }))
        })
        .await;
        assert_eq!(met.windows(), Some(true));
        assert!(met.told.iter().any(|net| matches!(net, Net::Uploaded { id: 1, result: Err(_), .. })));
        assert!(!met.ran.iter().any(|command| command.contains("upload")), "{:?}", met.ran);
    }

    #[tokio::test]
    async fn a_windows_draft_is_removed_only_by_a_checked_command() {
        fn updated(command: &str) -> Does {
            if command.starts_with("thinkterm host upload-remove --if-sha256 ") {
                says("thinkterm-discarded\r\n")
            } else {
                windows(command)
            }
        }
        let temp = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(temp.path(), b"abc").unwrap();
        for (host, expected) in [(updated as fn(&str) -> Does, true), (windows, false)] {
            let upload = Out::Upload {
                id: 3,
                draft: true,
                name: "a.png".into(),
                path: temp.path().display().to_string(),
            };
            let sent = meet(host, 10, vec![upload], |told| {
                told.iter().any(|net| matches!(net, Net::Uploaded { .. }))
            }).await;
            let file = sent.told.into_iter().find_map(|net| match net {
                Net::Uploaded { id: 3, result: Ok(_), draft } => draft,
                _ => None,
            }).expect("a completed draft has a receipt");
            assert!(file.path.starts_with(r"C:\Users\user\ThinkTerm_Uploads\tt-"));
            assert!(file.path.ends_with("-a.png"));
            let encoded = word(&file.path);
            let remove = Out::DiscardDraft { id: 3, file };
            let removed = meet(host, 10, vec![remove], |told| {
                told.iter().any(|net| matches!(net, Net::DraftDiscarded { .. }))
            }).await;
            assert!(removed.told.iter().any(|net| matches!(net,
                Net::DraftDiscarded { id: 3, removed } if *removed == expected
            )));
            // An old host rejecting the option must never get an unchecked retry.
            let commands: Vec<_> = removed.ran.iter().filter(|c| c.contains("upload-remove")).collect();
            assert_eq!(commands, [&format!(
                "thinkterm host upload-remove --if-sha256 ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad {}",
                encoded
            )]);
        }
    }

    /// A command set by hand says nothing of the shell it is run by, and a
    /// file may be called what is more of the command to one of them.
    #[tokio::test]
    async fn a_file_s_name_is_quoted_only_for_a_host_that_says_it_is_a_unix() {
        fn of(command: &str, name: Does) -> Does {
            match command {
                "/opt/run proxy" => Does::Echoes,
                SYSTEM => name,
                c if c.starts_with("/bin/sh -c 'd=") || c.starts_with("thinkterm host upload ") => {
                    says("\nthinkterm-upload /home/user/ThinkTerm_Uploads/a\n")
                }
                _ => Does::Fails("not that\n".into(), 1),
            }
        }
        let shells: [(fn(&str) -> Does, bool); 4] = [
            (|command| of(command, says("Welcome\nLinux\n")), true),
            (|command| of(command, Does::Fails(NO_SH.into(), 1)), false),
            (|command| of(command, says("MINGW64_NT-10.0-22631\n")), false),
            (|command| of(command, says("Something OS\n")), false),
        ];
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "x").unwrap();
        for (shell, unix) in shells {
            let upload = |id| Out::Upload {
                draft: false,
                id,
                name: "a&b'.png".into(),
                path: file.path().display().to_string(),
            };
            let uploads = vec![upload(1), upload(2)];
            let met = meet_through("/opt/run proxy", shell, 10, uploads, |told| {
                let done = |net: &&Net| matches!(net, Net::Uploaded { result: Ok(_), .. });
                told.iter().filter(done).count() == 2
            })
            .await;
            assert_eq!(met.ended.unwrap(), "closed by the client");
            let asked = |command: &&String| *command == SYSTEM;
            assert_eq!(met.ran.iter().filter(asked).count(), 1, "{:?}", met.ran);
            let sent: Vec<&String> = met
                .ran
                .iter()
                .filter(|command| command.contains("upload"))
                .collect();
            assert_eq!(sent.len(), 2, "{:?}", met.ran);
            for sent in sent {
                match unix {
                    true => assert!(sent.ends_with(r"' sh 'a&b'\''.png' 1"), "{sent}"),
                    false => assert_eq!(
                        sent,
                        "thinkterm host upload --name 612662272e706e67 --size 1"
                    ),
                }
            }
        }
    }

    #[tokio::test]
    async fn manual_proxies_classify_the_host_before_icons_and_status() {
        fn reply(command: &str, answer: Does) -> Does {
            match command {
                "custom proxy" => Does::Echoes,
                SYSTEM => answer,
                c if c == "thinkterm host tab-icons" || c.contains("thinkterm-tab-icons") =>
                    says("\nthinkterm-tab-icons\n\nthinkterm-tab-icons-end\n"),
                _ => says("@windows\n@t\n@e\n"),
            }
        }
        let hosts: [(fn(&str) -> Does, bool); 3] = [
            (|c| reply(c, Does::Fails(NO_SH.into(), 1)), false),
            (|c| reply(c, says("MINGW64_NT-10.0-22631\n")), false),
            (|c| reply(c, says("Linux\n")), true),
        ];
        let query = "one & two";
        for (host, unix) in hosts {
            let stats = Watch::Stats { interval: 5 };
            let processes = Watch::Processes { interval: 5, query: query.into() };
            let cli = (!unix).then_some(Cli::Named);
            let expected = [
                icons::settings_command(cli.as_ref()),
                stats.command(cli.as_ref()),
                processes.command(cli.as_ref()),
            ];
            let asks = vec![
                Out::MonitorOpen { generation: 1, watch: stats },
                Out::MonitorOpen { generation: 2, watch: processes },
            ];
            let met = meet_through("custom proxy", host, 10, asks, |told| {
                told.iter().any(|net| matches!(net, Net::TabIcons(_)))
                    && told.iter().filter(|net| matches!(net, Net::MonitorEnded { .. })).count() == 2
            }).await;
            assert_eq!(met.ended.unwrap(), "closed by the client");
            assert_eq!(&met.ran[..2], ["custom proxy", SYSTEM]);
            assert_eq!(met.ran.len(), 5);
            for command in expected {
                assert!(met.ran.contains(&command));
                if !unix {
                    assert!(command.starts_with("thinkterm host "));
                    assert!(!command.contains('&'));
                }
            }
        }
    }

    #[tokio::test]
    async fn a_host_with_room_for_one_question_beside_the_protocol_is_asked_again() {
        let met = meet(windows, 2, vec![], |told| {
            told.iter().any(|net| matches!(net, Net::Connected { .. }))
        })
        .await;
        assert_eq!(met.windows(), Some(true), "{:?} {:?}", met.ended, met.ran);
        assert_eq!(
            met.ran[..3],
            [
                cli::ask_login_shell(),
                cli::ask_sh(),
                cli::ASK_BY_NAME.to_string()
            ]
        );
    }

    #[tokio::test]
    async fn an_older_thinkterm_on_a_windows_computer_says_it_is_to_be_updated() {
        fn older(command: &str) -> Does {
            match command.starts_with("thinkterm host ") {
                true => Does::Fails(
                    "error: unrecognized subcommand 'host'\n\nUsage: thinkterm [COMMAND]\n".into(),
                    1,
                ),
                false => windows(command),
            }
        }
        let file = tempfile::NamedTempFile::new().unwrap();
        // The host rejects the command without reading stdin. Make the file
        // larger than its receive window so a writer cannot finish on its own.
        let window = russh::server::Config::default().window_size;
        file.as_file().set_len(u64::from(window) * 2).unwrap();
        let asks = vec![
            Out::Upload {
                draft: false,
                id: 1,
                name: "a".into(),
                path: file.path().display().to_string(),
            },
            Out::MonitorOpen {
                generation: 1,
                watch: Watch::Stats { interval: 5 },
            },
        ];
        let met = meet(older, 10, asks, |told| {
            told.iter().any(|net| matches!(net, Net::Uploaded { .. }))
                && told
                    .iter()
                    .any(|net| matches!(net, Net::MonitorEnded { .. }))
        })
        .await;
        let reasons: Vec<&str> = met
            .told
            .iter()
            .filter_map(|net| match net {
                Net::Uploaded {
                    result: Err(reason),
                    ..
                }
                | Net::MonitorEnded { reason, .. } => Some(reason.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            reasons,
            ["ThinkTerm on the host is too old for this: update it there"; 2]
        );
    }

    #[tokio::test]
    async fn a_windows_computer_that_runs_no_server_says_what_to_do_there() {
        fn no_server(command: &str) -> Does {
            match command.ends_with(" proxy") {
                true => Does::Fails(
                    "ERROR  thinkterm > could not reach the ThinkTerm server: connecting to sock; terminating\r\n".into(),
                    1,
                ),
                false => windows(command),
            }
        }
        let met = meet(no_server, 10, vec![], |_| false).await;
        assert_eq!(met.ended.unwrap(), NO_SERVER);
        // Its own words name a path of the person's: they are not passed on.
        assert!(!met.told.iter().any(|net| matches!(net, Net::Stderr(_))));
    }

    /// A session with a host of `shell` that goes through memory alone, so
    /// that nothing but the test's own clock is waited on; and what it ran.
    async fn in_memory(
        shell: fn(&str) -> Does,
    ) -> (client::Handle<HostKeyCheck>, Arc<Mutex<Vec<String>>>) {
        let (key, print) = new_key();
        let ran = Arc::new(Mutex::new(Vec::new()));
        let host = FakeHost {
            shell,
            room: 10,
            ran: Arc::clone(&ran),
            open: HashSet::new(),
            echoing: HashSet::new(),
        };
        let config = Arc::new(russh::server::Config {
            keys: vec![key],
            ..Default::default()
        });
        let (near, far) = tokio::io::duplex(64 << 10);
        tokio::spawn(async move {
            if let Ok(session) = russh::server::run_stream(config, far, host).await {
                let _ = session.await;
            }
        });
        let known = HostKeyCheck {
            known: Some(print),
            seen: Default::default(),
        };
        let mut session = client::connect_stream(Default::default(), near, known)
            .await
            .unwrap();
        assert!(session
            .authenticate_password("test", "test")
            .await
            .unwrap()
            .success());
        (session, ran)
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_does_not_end_its_answer_is_not_waited_for_nor_taken_for_windows() {
        fn silent(_: &str) -> Does {
            Does::Hangs
        }
        fn endless(_: &str) -> Does {
            Does::Repeats("x".repeat(8 << 10))
        }
        // Its login shell knows none of the first question, and its `sh`
        // does not come to an answer.
        fn slow_sh(command: &str) -> Does {
            match command.starts_with("sh -c ") {
                true => Does::Hangs,
                false if command == cli::ASK_BY_NAME => says(VERSION),
                false => Does::Fails("fish: Variables cannot be bracketed.\n".into(), 127),
            }
        }
        for (shell, asked, within) in [
            (silent as fn(&str) -> Does, 1, STEP),
            (endless, 1, OUTPUT_DEADLINE),
            (slow_sh, 4, STEP * 2),
        ] {
            let (session, ran) = in_memory(shell).await;
            let since = tokio::time::Instant::now();
            let err = format!("{:#}", find_cli(&session).await.unwrap_err());
            assert_eq!(err, "probing for thinkterm timed out");
            assert!(
                since.elapsed() <= within + Duration::from_secs(1),
                "{:?}",
                since.elapsed()
            );
            let ran = ran.lock().unwrap();
            assert_eq!(ran.len(), asked, "{ran:?}");
        }
    }

    #[tokio::test]
    async fn a_host_without_thinkterm_says_so_and_a_windows_one_is_not_offered_it() {
        fn bare_windows(command: &str) -> Does {
            Does::Fails(
                if command.starts_with("thinkterm ") {
                    NOT_THERE
                } else {
                    NO_SH
                }
                .into(),
                1,
            )
        }
        fn with_an_sh(command: &str) -> Does {
            match command.starts_with("thinkterm ") {
                true => Does::Fails(NOT_THERE.into(), 1),
                false => says("thinkterm-windows\nthinkterm-missing\n"),
            }
        }
        for shell in [bare_windows, with_an_sh] {
            let err = format!(
                "{:#}",
                meet(shell, 10, vec![], |_| false).await.ended.unwrap_err()
            );
            assert_eq!(err, NO_ANSWER);
        }
        fn bare(_: &str) -> Does {
            Does::Says("thinkterm-missing\n".into(), 127)
        }
        fn no_shell(_: &str) -> Does {
            Does::Says("This account is currently not available.\n".into(), 1)
        }
        for (shell, asked) in [(bare as fn(&str) -> Does, 1), (no_shell, 3)] {
            let met = meet(shell, 10, vec![], |_| false).await;
            let err = format!("{:#}", met.ended.unwrap_err());
            assert!(err.starts_with("no thinkterm on the host"), "{err}");
            assert_eq!(met.ran.len(), asked, "{:?}", met.ran);
        }
        // What a shell of another kind made of the question is not the reason.
        fn bare_fish(command: &str) -> Does {
            match command.starts_with("sh -c ") {
                true => bare(command),
                false => Does::Fails("fish: Unknown command\n".into(), 127),
            }
        }
        let met = meet(bare_fish, 10, vec![], |_| false).await;
        let err = format!("{:#}", met.ended.unwrap_err());
        assert_eq!(
            err,
            "no thinkterm on the host. Install it there, or set the host's remote command"
        );
    }

    #[tokio::test]
    async fn a_shell_of_another_kind_with_an_sh_beside_it_runs_the_program_from_its_path() {
        fn fish(command: &str) -> Does {
            match command {
                c if c.starts_with("sh -c ") => says("/home/user/.local/bin/thinkterm\n"),
                "exec '/home/user/.local/bin/thinkterm' cli --prefer-mux proxy" => Does::Echoes,
                c if c.starts_with("/bin/sh -c ") => {
                    says("\nthinkterm-tab-icons\n\nthinkterm-tab-icons-end\n")
                }
                _ => Does::Fails(
                    "fish: Variables cannot be bracketed. In fish, please use {$SHELL}.\n".into(),
                    127,
                ),
            }
        }
        let met = meet(fish, 10, vec![], |told| {
            told.iter().any(|net| matches!(net, Net::TabIcons(Ok(_))))
        })
        .await;
        assert_eq!(met.ended.as_ref().unwrap(), "closed by the client");
        assert_eq!(met.windows(), Some(false));
    }
}

/// Use the same explicitly selected test daemon for all loopback SSH
/// tests. On macOS the system daemon cannot start its own sandbox inside
/// a test sandbox that denies access to the user's SSH directory.
#[cfg(test)]
fn sshd_binary() -> Option<std::ffi::OsString> {
    std::env::var_os("THINKTERM_TEST_PQ_SSHD").or_else(|| {
        ["/usr/sbin/sshd", "/usr/bin/sshd"]
            .into_iter()
            .find(|path| std::path::Path::new(path).exists())
            .map(Into::into)
    })
}

/// A test's sshd, ended along with the test. `Child` has no `Drop` that ends
/// the process, so a test that panicked after starting one would leave it
/// running, listening on its port.
#[cfg(test)]
struct TestSshd(std::process::Child);

#[cfg(test)]
impl Drop for TestSshd {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Sign-in with a security key, end to end: the phone's signer, the key
/// held to the phone (a key in software, behind NFC's framing, as the
/// shell would pass its APDUs), and a real sshd checking the signature.
#[cfg(test)]
mod security_key_tests {
    use super::*;
    use crate::security_key::{SecurityKeyFailure, SecurityKeyHost, SecurityKeyLink, SecurityKeyPurpose, SecurityKeyTarget};
    use std::process::Command;
    use std::sync::Mutex;
    use thinkterm_security_key::nfc::ApduTransport;
    use thinkterm_security_key::soft::{SoftCard, SoftKey};
    use thinkterm_security_key::SkAlgorithm;

    struct HeldToThePhone {
        card: Mutex<SoftCard>,
        asked: Arc<Mutex<Vec<String>>>,
        lose_enrollment_reply: bool,
    }

    impl SecurityKeyHost for HeldToThePhone {
        fn begin(&self, purpose: SecurityKeyPurpose, target: Option<SecurityKeyTarget>, _key_name: String) {
            let target = target.map(|t| format!("{}@{}:{}", t.user, t.host, t.port)).unwrap_or_default();
            self.asked.lock().unwrap().push(format!("begin {purpose:?} {target}"));
        }
        fn end(&self) {
            self.asked.lock().unwrap().push("end".into());
        }
        fn ask_for_key(&self) {
            self.asked.lock().unwrap().push("key".into());
        }
        fn ask_for_touch(&self) {
            self.asked.lock().unwrap().push("touch".into());
        }
        fn ask_pin(&self, _retries: Option<u32>, _wrong: bool) -> Option<String> {
            self.lose_enrollment_reply.then(|| "4321".to_owned())
        }
        fn show_failure(&self, failure: SecurityKeyFailure) {
            self.asked.lock().unwrap().push(format!("failed {failure:?}"));
        }
        fn cancelled(&self) -> bool {
            false
        }
        fn link(&self) -> SecurityKeyLink {
            SecurityKeyLink::Nfc
        }
        fn link_name(&self) -> String {
            "Soft Key".into()
        }
        fn nfc_transceive(&self, apdu: Vec<u8>) -> Option<Vec<u8>> {
            let reply = self.card.lock().unwrap().transceive(&apdu).ok()?;
            if self.lose_enrollment_reply
                && apdu.starts_with(&[0x80, 0x10])
                && apdu.get(5) == Some(&thinkterm_security_key::ctap::MAKE_CREDENTIAL)
            {
                return None;
            }
            Some(reply)
        }
        fn usb_write(&self, _report: Vec<u8>) -> bool {
            false
        }
        fn usb_read(&self, _timeout_ms: u32) -> Option<Vec<u8>> {
            None
        }
    }

    #[test]
    fn a_lost_resident_enrollment_reply_is_recovered_without_reenrolling() {
        use crate::security_key::{create_security_key, load_security_keys, SecurityKeyOptions};
        let _turn = crate::security_key::TEST_HOST.lock().unwrap_or_else(|e| e.into_inner());
        let soft = SoftKey::new("NFC key").with_pin("4321");
        crate::security_key::set_security_key_host(Box::new(HeldToThePhone {
            card: Mutex::new(SoftCard::new(soft.clone())),
            asked: Default::default(),
            lose_enrollment_reply: true,
        }));
        let options = SecurityKeyOptions {
            resident: true,
            ..Default::default()
        };
        assert!(create_security_key(String::new(), options).is_none());
        assert_eq!(soft.touches(), 1);
        assert_eq!(load_security_keys().len(), 1);
    }

    #[tokio::test]
    async fn a_security_key_held_to_the_phone_signs_in() {
        let Some(sshd) = sshd_binary() else {
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        let made = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(path("host_key"))
            .status()
            .unwrap();
        assert!(made.success());
        let listed = Command::new("ssh-keygen")
            .args(["-l", "-E", "sha256", "-f"])
            .arg(path("host_key.pub"))
            .output()
            .unwrap();
        let fingerprint = String::from_utf8(listed.stdout)
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .to_string();

        let soft = SoftKey::new("Soft Key");
        let key = soft.credential(SkAlgorithm::EcdsaP256, 0);
        std::fs::write(path("authorized_keys"), format!("{}\n", key.public_line())).unwrap();
        let port = {
            let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            probe.local_addr().unwrap().port()
        };
        std::fs::write(
            path("sshd_config"),
            format!(
                "ListenAddress 127.0.0.1\nHostKey {}\nAuthorizedKeysFile {}\nPidFile {}\n\
                 AuthenticationMethods publickey\nUsePAM no\nStrictModes no\nPrintMotd no\n",
                path("host_key").display(),
                path("authorized_keys").display(),
                path("sshd.pid").display(),
            ),
        )
        .unwrap();
        let server = TestSshd(
            Command::new(sshd)
                .arg("-D")
                .arg("-e")
                .arg("-p")
                .arg(port.to_string())
                .arg("-f")
                .arg(path("sshd_config"))
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
        for _ in 0..50 {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        let _turn = crate::security_key::TEST_HOST.lock().unwrap_or_else(|e| e.into_inner());
        let asked = Arc::new(Mutex::new(vec![]));
        crate::security_key::set_security_key_host(Box::new(HeldToThePhone {
            card: Mutex::new(SoftCard::new(soft.clone())),
            asked: Arc::clone(&asked),
            lose_enrollment_reply: false,
        }));
        let user = String::from_utf8(Command::new("id").arg("-un").output().unwrap().stdout)
            .unwrap()
            .trim()
            .to_string();
        let begun = format!("begin SignIn {user}@127.0.0.1:{port}");
        let params = SshParams {
            request_id: "security-key".into(),
            host: "127.0.0.1".into(),
            port,
            other_addresses: Vec::new(),
            user,
            auth: Auth::KeyPem {
                pem: key.private_file(),
                passphrase: None,
            },
            known_host: Some(fingerprint),
            remote_command: "echo signed-in-with-a-security-key".into(),
            keepalive_secs: 0,
            jump: None,
            quic: false,
            quic_tailnet: false,
        };
        let (_sender, receiver) = unbounded_channel();
        let events = std::cell::RefCell::new(Vec::new());
        let result = tokio::time::timeout(
            Duration::from_secs(30),
            run(params, receiver, &|event| events.borrow_mut().push(event)),
        )
        .await;
        drop(server);
        let events = events.into_inner();
        let output: Vec<u8> = events
            .iter()
            .filter_map(|event| match event {
                Net::Data(data) => Some(data.clone()),
                _ => None,
            })
            .flatten()
            .collect();
        assert!(
            events.iter().any(|event| matches!(event, Net::Connected { .. })),
            "not signed in: {result:?}, asked {:?}",
            asked.lock().unwrap()
        );
        assert!(String::from_utf8_lossy(&output).contains("signed-in-with-a-security-key"));
        assert!(soft.touches() > 0);
        let asked = asked.lock().unwrap();
        assert_eq!(asked.first(), Some(&begun));
        assert_eq!(asked.last().map(String::as_str), Some("end"));
    }
}

#[cfg(test)]
mod tcp_tests {
    use super::*;

    #[tokio::test]
    async fn a_connection_sends_small_writes_at_once() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let stream = tcp("127.0.0.1", port).await.unwrap();
        assert!(stream.nodelay().unwrap());
    }
}

/// Sign-in against an sshd that offers no key exchange but the post-quantum
/// mlkem768x25519-sha256, OpenSSH's default from 10.0: russh has to agree on
/// it with ml-kem, or there is no session. Needs an sshd from OpenSSH 9.9 or
/// newer that runs as this user, named by THINKTERM_TEST_PQ_SSHD; without one
/// the test passes untried. Worth a run whenever russh or ml-kem moves.
#[cfg(test)]
mod post_quantum_tests {
    use super::*;
    use std::process::Command;

    #[tokio::test]
    async fn the_post_quantum_key_exchange_signs_in() {
        let Some(sshd) = std::env::var_os("THINKTERM_TEST_PQ_SSHD") else {
            eprintln!("untried: THINKTERM_TEST_PQ_SSHD names no sshd");
            return;
        };
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        for key in ["host_key", "client_key"] {
            let made = Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                .arg(path(key))
                .status()
                .unwrap();
            assert!(made.success());
        }
        let listed = Command::new("ssh-keygen")
            .args(["-l", "-E", "sha256", "-f"])
            .arg(path("host_key.pub"))
            .output()
            .unwrap();
        let fingerprint = String::from_utf8(listed.stdout)
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .to_string();
        std::fs::copy(path("client_key.pub"), path("authorized_keys")).unwrap();
        let port = {
            let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            probe.local_addr().unwrap().port()
        };
        std::fs::write(
            path("sshd_config"),
            format!(
                "ListenAddress 127.0.0.1\nHostKey {}\nAuthorizedKeysFile {}\nPidFile {}\n\
                 KexAlgorithms mlkem768x25519-sha256\nAuthenticationMethods publickey\n\
                 StrictModes no\nPrintMotd no\nLogLevel DEBUG1\n",
                path("host_key").display(),
                path("authorized_keys").display(),
                path("sshd.pid").display(),
            ),
        )
        .unwrap();
        let server = TestSshd(
            Command::new(sshd)
                .arg("-D")
                .arg("-e")
                .arg("-p")
                .arg(port.to_string())
                .arg("-f")
                .arg(path("sshd_config"))
                .stderr(std::fs::File::create(path("sshd.log")).unwrap())
                .spawn()
                .unwrap(),
        );
        for _ in 0..50 {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        let user = String::from_utf8(Command::new("id").arg("-un").output().unwrap().stdout)
            .unwrap()
            .trim()
            .to_string();
        let params = SshParams {
            request_id: "post-quantum".into(),
            host: "127.0.0.1".into(),
            port,
            other_addresses: Vec::new(),
            user,
            auth: Auth::KeyPem {
                pem: std::fs::read_to_string(path("client_key")).unwrap(),
                passphrase: None,
            },
            known_host: Some(fingerprint),
            remote_command: "echo signed-in-after-ml-kem".into(),
            keepalive_secs: 0,
            jump: None,
            quic: false,
            quic_tailnet: false,
        };
        let (_sender, receiver) = unbounded_channel();
        let events = std::cell::RefCell::new(Vec::new());
        let result = tokio::time::timeout(
            Duration::from_secs(30),
            run(params, receiver, &|event| events.borrow_mut().push(event)),
        )
        .await;
        drop(server);
        let log = std::fs::read_to_string(path("sshd.log")).unwrap_or_default();
        let events = events.into_inner();
        let output: Vec<u8> = events
            .iter()
            .filter_map(|event| match event {
                Net::Data(data) => Some(data.clone()),
                _ => None,
            })
            .flatten()
            .collect();
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Net::Connected { .. })),
            "not signed in: {result:?}\n{log}"
        );
        assert!(
            String::from_utf8_lossy(&output).contains("signed-in-after-ml-kem"),
            "{result:?}"
        );
        assert!(
            log.contains("kex: algorithm: mlkem768x25519-sha256"),
            "{log}"
        );
    }
}

/// The install's commands on a real sshd: what they print, line by line,
/// and how they end, their input held open as the installer's is. Only
/// harmless commands run; the installer itself never does here.
#[cfg(test)]
mod install_tests {
    use super::*;
    use crate::install::Host;
    use std::process::Command;

    /// A signed-in session to a test sshd of this user's, and the sshd.
    async fn reached(dir: &std::path::Path) -> Option<(Remote, TestSshd)> {
        let (params, server) = sshd_of_this_user(dir, "")?;
        let signed = signed_in(&params, &|_: Net| {}).await.expect("signed in");
        Some((Remote(signed), server))
    }

    /// A test sshd of this user's, with `more` in its config, and what signs
    /// in to it.
    fn sshd_of_this_user(dir: &std::path::Path, more: &str) -> Option<(SshParams, TestSshd)> {
        let sshd = sshd_binary()?;
        let path = |name: &str| dir.join(name);
        for key in ["host_key", "user_key"] {
            let made = Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", "", "-f"]).arg(path(key)).status().unwrap();
            assert!(made.success());
        }
        let listed = Command::new("ssh-keygen").args(["-l", "-E", "sha256", "-f"]).arg(path("host_key.pub")).output().unwrap();
        let fingerprint = String::from_utf8(listed.stdout).unwrap().split_whitespace().nth(1).unwrap().to_string();
        std::fs::copy(path("user_key.pub"), path("authorized_keys")).unwrap();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        std::fs::write(
            path("sshd_config"),
            format!(
                "ListenAddress 127.0.0.1\nHostKey {}\nAuthorizedKeysFile {}\nPidFile {}\n\
                 AuthenticationMethods publickey\nUsePAM no\nStrictModes no\nPrintMotd no\n{more}",
                path("host_key").display(),
                path("authorized_keys").display(),
                path("sshd.pid").display(),
            ),
        )
        .unwrap();
        let server = TestSshd(
            Command::new(sshd)
                .args(["-D", "-e", "-p", &port.to_string(), "-f"])
                .arg(path("sshd_config"))
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        );
        for _ in 0..50 {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let user = String::from_utf8(Command::new("id").arg("-un").output().unwrap().stdout).unwrap().trim().to_string();
        let params = SshParams {
            request_id: "install".into(),
            host: "127.0.0.1".into(),
            port,
            other_addresses: Vec::new(),
            user,
            auth: Auth::KeyPem { pem: std::fs::read_to_string(path("user_key")).unwrap(), passphrase: None },
            known_host: Some(fingerprint),
            remote_command: String::new(),
            keepalive_secs: 0,
            jump: None,
            quic: false,
            quic_tailnet: false,
        };
        Some((params, server))
    }

    #[tokio::test]
    async fn cancelling_after_the_last_byte_leaves_a_completed_folder_upload_alone() {
        let dir = tempfile::tempdir().unwrap();
        let Some((remote, _server)) = reached(dir.path()).await else { return };
        let folder = dir.path().join("shared");
        std::fs::create_dir(&folder).unwrap();
        let source = dir.path().join("source");
        std::fs::write(&source, b"sent").unwrap();
        let (tx, cancel) = tokio::sync::watch::channel(false);
        let progress = |sent, total| {
            if sent == total { tx.send_replace(true); }
        };
        let (path, _) = upload(
            &remote.0.session, None, "file", source.to_str().unwrap(), false,
            folder.to_str(), &cancel, &progress, &|| {},
        ).await.unwrap();
        assert!(*cancel.borrow());
        assert_eq!(std::fs::read(path).unwrap(), b"sent");
    }

    /// Over SSH as over QUIC: let go of while its writes wait on a host
    /// that takes in nothing more -- the channel's window full, its command
    /// reading none of it -- the connection ends soon after all the same,
    /// not once the command reads or ends, which may be never.
    #[tokio::test]
    async fn a_write_stuck_on_a_full_channel_does_not_keep_a_connection_let_go_of() {
        let dir = tempfile::tempdir().unwrap();
        let Some((mut params, _server)) = sshd_of_this_user(dir.path(), "") else {
            return;
        };
        params.remote_command = "sleep 60".into();
        let (out, out_rx) = unbounded_channel();
        let told = std::cell::RefCell::new(Vec::new());
        let deliver = |net| told.borrow_mut().push(net);
        let going = run(params, out_rx, &deliver);
        tokio::pin!(going);
        // Far more than the channel's window and the command's pipe hold.
        for _ in 0..256 {
            out.send(Out::Bytes(vec![0; 64 * 1024], Default::default())).unwrap();
        }
        let early = tokio::time::timeout(Duration::from_secs(5), going.as_mut()).await;
        assert!(early.is_err(), "ended before it was let go of: {early:?}");
        assert!(told
            .borrow()
            .iter()
            .any(|net| matches!(net, Net::Connected { quic: None, .. })));
        // As the link lets go (`SshLink::let_go`): its last word, then its
        // sender dropped.
        out.send(Out::Unanswered).unwrap();
        drop(out);
        let let_go = tokio::time::Instant::now();
        let ended = tokio::time::timeout(LET_GO_WRITE + Duration::from_secs(3), going).await;
        assert!(ended.is_ok(), "still held, its write waiting");
        assert!(let_go.elapsed() >= LET_GO_WRITE, "the write had its grace");
    }

    /// The files page over a whole connection, beside the protocol's channel:
    /// a folder, a file in it, a copy of that, and one sent into the folder,
    /// which keeps what it had under that name. A host without SFTP says so,
    /// and takes a file all the same.
    #[tokio::test]
    async fn a_folder_is_looked_at_and_sent_to_over_a_whole_connection() {
        use files::Ask;
        use serde_json::{json, Value};
        /// What comes of `ask`, less how much of it is here so far.
        async fn answer(out: &UnboundedSender<Out>, said: &mut UnboundedReceiver<Net>, ask: Out) -> Value {
            out.send(ask).unwrap();
            loop {
                match said.recv().await.expect("still connected") {
                    Net::Files(files) => {
                        let files: Value = serde_json::from_str(&files.json(Some("1:2".into()))).unwrap();
                        if files.get("here").is_none() {
                            return files;
                        }
                    }
                    Net::Uploaded { result, .. } => return json!(result.expect("it lands")),
                    _ => {}
                }
            }
        }
        for sftp in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let more = if sftp { "Subsystem sftp internal-sftp\n" } else { "" };
            let Some((mut params, _server)) = sshd_of_this_user(dir.path(), more) else {
                return;
            };
            params.remote_command = "cat".into();
            let folder = dir.path().join("it's a folder");
            let (copies, mine) = (dir.path().join("copies"), dir.path().join("mine"));
            std::fs::create_dir(&folder).unwrap();
            std::fs::create_dir(&copies).unwrap();
            std::fs::write(folder.join("a.txt"), "theirs").unwrap();
            std::fs::write(&mine, "mine").unwrap();
            let text = |path: &std::path::Path| path.to_str().unwrap().to_string();

            let (out, out_rx) = unbounded_channel();
            let (tell, mut said) = unbounded_channel();
            let deliver = |net| drop(tell.send(net));
            let asking = async {
                let list = Ask::List { request: 1, folders: vec![text(&folder)] };
                let listed = answer(&out, &mut said, Out::Files(list)).await;
                if sftp {
                    assert_eq!(listed["list"]["path"], json!(text(&folder)));
                    assert_eq!(listed["list"]["entries"], json!([{ "name": "a.txt", "kind": "file", "size": "6 B" }]));
                    assert_eq!(listed["list"]["upload"], json!(true));
                    let (path, into) = (text(&folder.join("a.txt")), text(&copies));
                    let read = Ask::Read { request: 2, path: path.clone(), into: into.clone() };
                    let read = answer(&out, &mut said, Out::Files(read)).await;
                    assert!(read["file"].to_string().contains("theirs"), "{read}");
                    let copy = answer(&out, &mut said, Out::Files(Ask::Download { request: 3, path, into })).await;
                    assert_eq!(copy["saved"], json!(text(&copies.join("a.txt"))));
                    assert_eq!(std::fs::read(copies.join("a.txt")).unwrap(), b"theirs");
                } else {
                    assert_eq!(listed["error"], json!("off"));
                }
                let upload = Out::UploadTo {
                    id: 4,
                    name: "a.txt".into(),
                    path: text(&mine),
                    folder: text(&folder),
                };
                let landed = answer(&out, &mut said, upload).await;
                assert_eq!(landed, json!(text(&folder.join("a (1).txt"))));
                assert_eq!(std::fs::read(folder.join("a (1).txt")).unwrap(), b"mine");
                assert_eq!(std::fs::read(folder.join("a.txt")).unwrap(), b"theirs");
                assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 2, "and nothing else is left there");
            };
            tokio::select! {
                ended = run(params, out_rx, &deliver) => panic!("it ended: {ended:?}"),
                asked = tokio::time::timeout(Duration::from_secs(30), asking) => asked.expect("answered in time"),
            }
        }
    }

    #[tokio::test]
    async fn the_install_reads_the_hosts_answers_and_lines_and_how_it_ended() {
        let dir = tempfile::tempdir().unwrap();
        let Some((remote, _server)) = reached(dir.path()).await else {
            return;
        };
        // A probe's answer is what it printed on stdout.
        let said = remote.capture("{ echo one; echo two >&2; printf three; }").await.unwrap();
        assert_eq!(said, "one\nthree");

        // The input is read by its exact length while ours stays open, as
        // the installer's payload is; lines come whole whatever the reads,
        // from either stream, and the last without its newline too.
        let payload = vec![b'x'; 200_000];
        let command = "head -c 200000 > /dev/null && echo got-it; printf 'part'; sleep 0.2; printf 'ial\\n'; \
                       echo on-stderr >&2; printf 'no newline'; exit 7";
        let mut lines = Vec::new();
        let status = tokio::time::timeout(Duration::from_secs(20), remote.relay(command, payload, &mut |line| lines.push(line)))
            .await
            .expect("the command ended without our input ending")
            .unwrap();
        assert_eq!(status, Some(7));
        assert!(lines.iter().all(|line| !line.contains('\n')), "{lines:?}");
        assert!(lines.contains(&"got-it".to_string()), "{lines:?}");
        assert!(lines.contains(&"partial".to_string()), "{lines:?}");
        assert!(lines.contains(&"on-stderr".to_string()), "{lines:?}");
        assert_eq!(lines.last().map(String::as_str), Some("no newline"), "{lines:?}");

        // A command with nothing to read, and a clean exit.
        let mut lines = Vec::new();
        let status = remote.relay("{ echo done; } </dev/null", Vec::new(), &mut |line| lines.push(line)).await.unwrap();
        assert_eq!((status, lines), (Some(0), vec!["done".to_string()]));
    }

    #[test]
    fn lines_come_without_their_newline() {
        // Each line once, with no blank one after it, so a download's
        // progress lines can take each other's place in the log.
        let mut pending = b"one\n    1.0 MB 2% of 40.0 MB\r\n\nthr".to_vec();
        let mut lines = Vec::new();
        take_lines(&mut pending, &mut |line| lines.push(line));
        assert_eq!(lines, ["one", "    1.0 MB 2% of 40.0 MB\r", ""]);
        assert_eq!(pending, b"thr");
    }

    #[test]
    fn a_long_line_comes_in_pieces() {
        let mut pending = vec![b'a'; INSTALL_LINE + 10];
        pending.extend_from_slice(b"\nrest");
        let mut lines = Vec::new();
        take_lines(&mut pending, &mut |line| lines.push(line));
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].len(), INSTALL_LINE);
        assert_eq!(lines[1], "a".repeat(10));
        assert_eq!(pending, b"rest");
    }
}

#[cfg(test)]
mod quic_tests {
    use super::*;
    use russh::server::{Auth as Answer, ChannelOpenHandle, Msg, Session};
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::net::{Ipv4Addr, SocketAddr};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use crate::quic::one_at_a_time;
    use thinkterm_quic::Identity;

    /// Where the app's CLI is on the stand-in host.
    const CLI: &str = "/opt/tt/bin/thinkterm";

    /// The CLI there, as the app finds it.
    fn the_cli() -> Cli {
        Cli::At(CLI.into())
    }

    /// A stand-in for the host's mux server over QUIC, on this machine's
    /// loopback: it lets the app's key in, and sends back what it reads
    /// -- unless told to say nothing.
    struct MuxServer {
        identity: Identity,
        admitted: Arc<thinkterm_quic::Admitted>,
        endpoint: thinkterm_quic::Endpoint,
        at: SocketAddr,
        connections: Arc<Mutex<Vec<thinkterm_quic::Connection>>>,
    }

    /// An SSH response and the server which must admit the requested key.
    #[derive(Clone)]
    struct FakeCreds {
        reply: Vec<u8>,
        admitted: Arc<thinkterm_quic::Admitted>,
    }

    /// What a stand-in does with what comes on a stream.
    #[derive(Clone, Copy)]
    enum Serves {
        /// Says it back.
        Echo,
        /// Reads it and says nothing.
        Reads,
        /// Reads nothing: the stream's window, once full, stays full.
        Nothing,
    }

    impl MuxServer {
        fn new(echo: bool) -> Self {
            Self::serving(if echo { Serves::Echo } else { Serves::Reads })
        }

        /// One that takes in nothing that comes on a stream.
        fn deaf() -> Self {
            Self::serving(Serves::Nothing)
        }

        fn serving(serves: Serves) -> Self {
            let identity = Identity::generate().unwrap();
            let admitted = Arc::new(thinkterm_quic::Admitted::new(Duration::from_secs(60 * 60)));
            let config = thinkterm_quic::server_config(&identity, Arc::clone(&admitted)).unwrap();
            let (endpoint, port) = thinkterm_quic::bind_server(Ipv4Addr::LOCALHOST.into(), 0..=0, config).unwrap();
            let connections = Arc::new(Mutex::new(Vec::new()));
            let (accepting, kept) = (endpoint.clone(), Arc::clone(&connections));
            thinkterm_quic::spawn(async move {
                while let Some(incoming) = accepting.accept().await {
                    let kept = Arc::clone(&kept);
                    thinkterm_quic::spawn(async move {
                        let Ok(connection) = incoming.await else {
                            return;
                        };
                        kept.lock().unwrap().push(connection.clone());
                        while let Ok((mut send, mut recv)) = connection.accept_bi().await {
                            thinkterm_quic::spawn(async move {
                                if matches!(serves, Serves::Nothing) {
                                    // Held open, unread.
                                    let _held = (send, recv);
                                    match std::future::pending::<std::convert::Infallible>().await {}
                                }
                                let mut buf = vec![0u8; 64 * 1024];
                                while let Ok(Some(n)) = recv.read(&mut buf).await {
                                    if matches!(serves, Serves::Echo) && send.write_all(&buf[..n]).await.is_err() {
                                        break;
                                    }
                                }
                            })
                            .detach();
                        }
                    })
                    .detach();
                }
            })
            .detach();
            Self {
                identity,
                admitted,
                endpoint,
                at: SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port),
                connections,
            }
        }

        /// Tests that dial directly arrange admission without the SSH fixture.
        fn admit_client(&self) -> Identity {
            let client = Identity::generate().unwrap();
            self.admitted.admit(client.public_key()).unwrap();
            client
        }

        fn keep_ticket(&self, target: &crate::quic::Target, at: SocketAddr) {
            let client = crate::quic::keep_a_ticket(target, self.identity.public_key(), &[at]);
            self.admitted.admit(client.public_key()).unwrap();
        }

        /// What the server says over SSH for it to be reached at `at`.
        fn asked(&self, at: SocketAddr) -> crate::quic::Asked {
            crate::quic::Asked {
                server_key: self.identity.public_key().to_vec(),
                server: at,
                idle_lifetime: Duration::from_secs(60 * 60),
            }
        }

        /// What `cli quic-creds` prints for it.
        fn creds(&self, port: u16) -> FakeCreds {
            self.creds_at("127.0.0.1", port)
        }

        /// The same, said for `address`.
        fn creds_at(&self, address: &str, port: u16) -> FakeCreds {
            let mut out = Vec::new();
            codec::Pdu::GetQuicCredsResponse(codec::GetQuicCredsResponse {
                server_key: self.identity.public_key().to_vec(),
                address: address.into(),
                port,
                idle_lifetime_secs: 60 * 60,
            })
            .encode(&mut out, 0)
            .unwrap();
            FakeCreds { reply: out, admitted: Arc::clone(&self.admitted) }
        }

        fn connections(&self) -> usize {
            self.connections.lock().unwrap().len()
        }

        /// How many of its connections are open still.
        fn open(&self) -> usize {
            self.connections.lock().unwrap().iter().filter(|connection| connection.close_reason().is_none()).count()
        }

        /// Waits until it has heard that every connection it had is closed.
        /// The app's goodbye goes out by itself, after its end of the
        /// connection is done: a path cut at once may take it too.
        async fn all_closed(&self) {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
            while self.open() > 0 {
                assert!(tokio::time::Instant::now() < deadline, "{} open still", self.open());
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        /// Closes every connection it has with `code`.
        fn close_all(&self, code: u32) {
            for connection in self.connections.lock().unwrap().iter() {
                connection.close(code.into(), b"");
            }
        }
    }

    impl Drop for MuxServer {
        fn drop(&mut self) {
            self.endpoint.close(0u32.into(), b"");
        }
    }

    /// A UDP path between the app and `server` that can be cut: while it
    /// is, nothing gets through either way.
    struct Path {
        at: SocketAddr,
        cut: Arc<AtomicBool>,
        done: Arc<AtomicBool>,
    }

    impl Path {
        fn to(server: SocketAddr) -> Self {
            let socket = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            socket.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
            let at = socket.local_addr().unwrap();
            let (cut, done) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
            let (cutting, ending) = (Arc::clone(&cut), Arc::clone(&done));
            std::thread::spawn(move || {
                let (mut client, mut buf) = (None, [0u8; 2048]);
                while !ending.load(Ordering::Acquire) {
                    let Ok((n, from)) = socket.recv_from(&mut buf) else {
                        continue;
                    };
                    if cutting.load(Ordering::Acquire) {
                        continue;
                    }
                    if from == server {
                        if let Some(client) = client {
                            let _ = socket.send_to(&buf[..n], client);
                        }
                    } else {
                        client = Some(from);
                        let _ = socket.send_to(&buf[..n], server);
                    }
                }
            });
            Self { at, cut, done }
        }
    }

    impl Drop for Path {
        fn drop(&mut self) {
            self.done.store(true, Ordering::Release);
        }
    }

    fn params(port: u16, fingerprint: Option<String>) -> SshParams {
        SshParams {
            request_id: "quic".into(),
            host: "127.0.0.1".into(),
            port,
            other_addresses: Vec::new(),
            user: "someone".into(),
            auth: Auth::Password("test-secret".into()),
            known_host: fingerprint,
            remote_command: String::new(),
            keepalive_secs: 0,
            jump: None,
            quic: true,
            quic_tailnet: false,
        }
    }

    /// A stand-in for a host with ThinkTerm, over SSH: it lets `someone`
    /// in with a password, has its CLI at `CLI`, answers `quic-creds` with
    /// what `creds` holds -- or as a CLI that found no mux server does,
    /// holding nothing -- and runs the proxy, the chat's bridge and any
    /// command that starts with "hold " as an echo, held open; an upload
    /// it takes in and never answers. It notes
    /// every command, and the sessions it has, to cut them; while
    /// `drop_after_login` holds, ends each session soon after letting it
    /// in (`kill`), as a host that allows no more does; and answers a
    /// login, saying it was asked, once `stall_login` no longer holds, and
    /// `quic-creds` once `stall_creds` does not.
    struct FakeHost {
        logins: Arc<AtomicUsize>,
        commands: Arc<Mutex<Vec<String>>>,
        creds: Arc<Mutex<Option<FakeCreds>>>,
        echoing: HashSet<russh::ChannelId>,
        drop_after_login: Arc<AtomicBool>,
        kill: Arc<tokio::sync::Notify>,
        stall_login: Arc<AtomicBool>,
        login_asked: Arc<tokio::sync::Notify>,
        stall_creds: Arc<AtomicBool>,
    }

    impl russh::server::Handler for FakeHost {
        type Error = anyhow::Error;
        async fn auth_password(&mut self, user: &str, password: &str) -> Result<Answer> {
            if self.stall_login.load(Ordering::SeqCst) {
                self.login_asked.notify_one();
            }
            while self.stall_login.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            if user != "someone" || password != "test-secret" {
                return Ok(Answer::reject());
            }
            self.logins.fetch_add(1, Ordering::SeqCst);
            if self.drop_after_login.load(Ordering::SeqCst) {
                let kill = Arc::clone(&self.kill);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    kill.notify_one();
                });
            }
            Ok(Answer::Accept)
        }
        async fn channel_open_session(&mut self, _: russh::Channel<Msg>, reply: ChannelOpenHandle, _: &mut Session) -> Result<()> {
            reply.accept().await;
            Ok(())
        }
        async fn exec_request(&mut self, channel: russh::ChannelId, command: &[u8], session: &mut Session) -> Result<()> {
            let command = String::from_utf8_lossy(command).to_string();
            self.commands.lock().unwrap().push(command.clone());
            session.channel_success(channel)?;
            if command.ends_with(" proxy") || command.contains(" agent chat ") || command.starts_with("hold ") {
                self.echoing.insert(channel);
                return Ok(());
            }
            // An upload: the file is taken in, and nothing said of it.
            if command.contains(".thinkterm-upload.") {
                return Ok(());
            }
            if command.contains(" quic-creds ") {
                while self.stall_creds.load(Ordering::SeqCst) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                match self.creds.lock().unwrap().clone() {
                    Some(creds) => {
                        // Like quic-creds, only admit the key sent by this SSH client.
                        let (_, hex) = command.split_once("--client-key ").context("client key")?;
                        anyhow::ensure!(hex.len() == 2 * thinkterm_quic::PUBLIC_KEY_LEN, "client key length");
                        let mut key = Vec::new();
                        for pair in hex.as_bytes().chunks_exact(2) {
                            key.push(u8::from_str_radix(std::str::from_utf8(pair)?, 16)?);
                        }
                        creds.admitted.admit(&key)?;
                        session.data(channel, creds.reply)?;
                        session.exit_status_request(channel, 0)?;
                    }
                    None => {
                        session.extended_data(channel, 1, &b"Error: no mux server is running\n"[..])?;
                        session.exit_status_request(channel, 4)?;
                    }
                }
            } else {
                // The probe for the CLI, and the rest: where the CLI is.
                session.data(channel, format!("{CLI}\n").into_bytes())?;
                session.exit_status_request(channel, 0)?;
            }
            session.eof(channel)?;
            session.close(channel)?;
            Ok(())
        }
        async fn data(&mut self, channel: russh::ChannelId, data: &[u8], session: &mut Session) -> Result<()> {
            if self.echoing.contains(&channel) {
                session.data(channel, data.to_vec())?;
            }
            Ok(())
        }
    }

    /// The stand-in host, on a port of its own for as long as the test
    /// runs.
    struct Host {
        port: u16,
        fingerprint: String,
        logins: Arc<AtomicUsize>,
        commands: Arc<Mutex<Vec<String>>>,
        creds: Arc<Mutex<Option<FakeCreds>>>,
        drop_after_login: Arc<AtomicBool>,
        stall_login: Arc<AtomicBool>,
        login_asked: Arc<tokio::sync::Notify>,
        stall_creds: Arc<AtomicBool>,
        /// The way to each session, and where to tell it to go quiet.
        sessions: Arc<Mutex<Vec<(tokio::task::AbortHandle, Arc<tokio::sync::Notify>)>>>,
    }

    impl Host {
        async fn new() -> Self {
            let key = russh::keys::PrivateKey::random(
                &mut crate::SysRng(ring::rand::SystemRandom::new()),
                russh::keys::Algorithm::Ed25519,
            )
            .unwrap();
            let fingerprint = key.public_key().fingerprint(HashAlg::Sha256).to_string();
            let config = Arc::new(russh::server::Config {
                keys: vec![key],
                auth_rejection_time: Duration::ZERO,
                auth_rejection_time_initial: Some(Duration::ZERO),
                ..Default::default()
            });
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let host = Self {
                port,
                fingerprint,
                logins: Default::default(),
                commands: Default::default(),
                creds: Default::default(),
                drop_after_login: Default::default(),
                stall_login: Default::default(),
                login_asked: Default::default(),
                stall_creds: Default::default(),
                sessions: Default::default(),
            };
            let (logins, commands, creds, drop_after_login, sessions) = (
                Arc::clone(&host.logins),
                Arc::clone(&host.commands),
                Arc::clone(&host.creds),
                Arc::clone(&host.drop_after_login),
                Arc::clone(&host.sessions),
            );
            let (stall_login, login_asked) = (Arc::clone(&host.stall_login), Arc::clone(&host.login_asked));
            let stall_creds = Arc::clone(&host.stall_creds);
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let kill = Arc::new(tokio::sync::Notify::new());
                    let handler = FakeHost {
                        logins: Arc::clone(&logins),
                        commands: Arc::clone(&commands),
                        creds: Arc::clone(&creds),
                        echoing: HashSet::new(),
                        drop_after_login: Arc::clone(&drop_after_login),
                        kill: Arc::clone(&kill),
                        stall_login: Arc::clone(&stall_login),
                        login_asked: Arc::clone(&login_asked),
                        stall_creds: Arc::clone(&stall_creds),
                    };
                    // The session runs on a task of russh's own: what can
                    // be cut is the way to it.
                    let (mut near, far) = tokio::io::duplex(64 * 1024);
                    let config = Arc::clone(&config);
                    tokio::spawn(async move {
                        if let Ok(session) = russh::server::run_stream(config, far, handler).await {
                            let _ = session.await;
                        }
                    });
                    let quiet = Arc::new(tokio::sync::Notify::new());
                    let gone_quiet = Arc::clone(&quiet);
                    let way = tokio::spawn(async move {
                        let mut stream = stream;
                        tokio::select! {
                            _ = tokio::io::copy_bidirectional(&mut stream, &mut near) => {}
                            () = kill.notified() => {}
                            () = gone_quiet.notified() => {
                                // Held open, and nothing goes either way:
                                // as a NAT that forgot the connection.
                                std::future::pending::<()>().await;
                            }
                        }
                    });
                    sessions.lock().unwrap().push((way.abort_handle(), quiet));
                }
            });
            host
        }

        fn params(&self) -> SshParams {
            params(self.port, Some(self.fingerprint.clone()))
        }

        /// How many of its commands asked for QUIC, and ran the proxy.
        fn asked(&self) -> (usize, usize) {
            let commands = self.commands.lock().unwrap();
            let creds = commands.iter().filter(|command| command.contains(" quic-creds ")).count();
            let proxies = commands.iter().filter(|command| command.ends_with(" proxy")).count();
            (creds, proxies)
        }

        /// Ends every SSH session it has, as a network change ends them.
        fn cut(&self) {
            for (session, _) in self.sessions.lock().unwrap().drain(..) {
                session.abort();
            }
        }

        /// Has every SSH session it has go quiet, without a word.
        fn quieten(&self) {
            for (_, quiet) in self.sessions.lock().unwrap().iter() {
                quiet.notify_one();
            }
        }
    }

    /// What the network thread told the core.
    #[derive(Default)]
    struct Told(RefCell<Vec<Net>>);

    impl Told {
        fn tell(&self, net: Net) {
            self.0.borrow_mut().push(net);
        }

        fn assert_changed_key(&self, host: &Host) {
            let events = self.0.borrow();
            assert!(!events.iter().any(|net| matches!(net, Net::HostKeyRequired { .. })));
            let mut changes = events.iter().filter_map(|net| match net {
                Net::HostKeyChanged(change) => Some(change),
                _ => None,
            });
            let change = changes.next().expect("the stopped connection offers a key review");
            assert!(!change.jump && change.fingerprint == host.fingerprint);
            assert!(changes.next().is_none());
        }

        /// Whether it said it connected, and over QUIC.
        fn connected(&self) -> Option<bool> {
            self.0.borrow().iter().find_map(|net| match net {
                Net::Connected { quic, .. } => Some(quic.is_some()),
                _ => None,
            })
        }

        fn quic_path(&self) -> Option<crate::quic::Path> {
            self.0.borrow().iter().find_map(|net| match net {
                Net::Connected { quic, .. } => quic.clone(),
                _ => None,
            })
        }

        fn data(&self) -> Vec<u8> {
            self.0
                .borrow()
                .iter()
                .filter_map(|net| match net {
                    Net::Data(data) => Some(data.clone()),
                    _ => None,
                })
                .flatten()
                .collect()
        }

        fn icons(&self) -> Option<Result<(), String>> {
            self.0.borrow().iter().rev().find_map(|net| match net {
                Net::TabIcons(read) => Some(read.as_ref().map(|_| ()).map_err(String::clone)),
                _ => None,
            })
        }

        fn uploaded(&self, id: u64) -> Option<Result<String, String>> {
            self.0.borrow().iter().find_map(|net| match net {
                Net::Uploaded { id: done, result, .. } if *done == id => Some(result.clone()),
                _ => None,
            })
        }

        fn chat_ended(&self, generation: u64) -> Option<String> {
            self.0.borrow().iter().find_map(|net| match net {
                Net::ChatEnded { generation: ended, reason, .. } if *ended == generation => Some(reason.clone()),
                _ => None,
            })
        }

        fn chat_lines(&self, generation: u64) -> usize {
            let told = self.0.borrow();
            told.iter().filter(|net| matches!(net, Net::ChatLine { generation: of, .. } if *of == generation)).count()
        }

        /// How much of upload `id` went, of how much, as last told.
        fn upload_sent(&self, id: u64) -> Option<(u64, u64)> {
            self.0.borrow().iter().rev().find_map(|net| match net {
                Net::UploadProgress { id: of, sent, total } if *of == id => Some((*sent, *total)),
                _ => None,
            })
        }

        /// How often the server status channel `generation` opened.
        fn monitor_opened(&self, generation: u64) -> usize {
            let told = self.0.borrow();
            told.iter().filter(|net| matches!(net, Net::MonitorOpened { generation: of, .. } if *of == generation)).count()
        }

        fn monitor_ended(&self, generation: u64) -> Option<String> {
            self.0.borrow().iter().find_map(|net| match net {
                Net::MonitorEnded { generation: ended, reason } if *ended == generation => Some(reason.clone()),
                _ => None,
            })
        }
    }

    /// Runs `going` -- a connection's network side -- until `done` holds,
    /// within `within`; its end instead, if it ends first.
    async fn until<F: Future<Output = Result<String>>>(
        mut going: std::pin::Pin<&mut F>,
        within: Duration,
        done: impl Fn() -> bool,
    ) -> Option<Result<String>> {
        let deadline = tokio::time::Instant::now() + within;
        loop {
            if done() {
                return None;
            }
            assert!(tokio::time::Instant::now() < deadline, "not done within {within:?}");
            tokio::select! {
                ended = &mut going => return Some(ended),
                () = tokio::time::sleep(Duration::from_millis(20)) => {}
            }
        }
    }

    /// Runs `going` to its end, within `within`.
    async fn ended<F: Future<Output = Result<String>>>(going: std::pin::Pin<&mut F>, within: Duration) -> Result<String> {
        tokio::time::timeout(within, going).await.expect("it ends in time")
    }

    /// Runs `going` for `long`: its end, if it ends.
    async fn runs_for<F: Future<Output = Result<String>>>(going: std::pin::Pin<&mut F>, long: Duration) -> Option<Result<String>> {
        tokio::time::timeout(long, going).await.ok()
    }

    #[tokio::test]
    async fn a_large_mux_write_crosses_both_carriers_once_and_marks_completion() {
        let _one = one_at_a_time();
        let server = MuxServer::new(true);
        let host = Host::new().await;
        *host.creds.lock().unwrap() = Some(server.creds(server.at.port()));
        for quic in [true, false] {
            let mut params = host.params();
            params.quic = quic;
            let (events, mut receive) = unbounded_channel();
            let out = spawn(params, Box::new(move |net| { let _ = events.send(net); }));
            let writes = Writes::default();
            let sent = Arc::new(OnceLock::new());
            let data: Vec<_> = (0..4 * 1024 * 1024).map(|i| (i % 251) as u8).collect();
            let mut received = 0;
            let mut window_moved = false;
            // This checks delivery, not throughput on a debug builder.
            // Window notifications alone must never keep a stuck echo alive.
            let carrier = if quic { "QUIC" } else { "SSH" };
            let idle = Duration::from_secs(15);
            let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
            let mut until = tokio::time::Instant::now() + idle;
            let mut stage = "connecting";
            loop {
                let net = tokio::time::timeout_at(until.min(deadline), receive.recv()).await
                    .unwrap_or_else(|_| panic!("{carrier} timed out {stage} after {received} bytes"))
                    .expect("the carrier reports its close");
                match net {
                    Net::Connected { quic: actual, .. } => {
                        assert_eq!(actual.is_some(), quic);
                        out.send(Out::Bytes(data.clone(), writes.mark(Some(sent.clone())))).unwrap();
                        stage = "receiving the echo";
                    }
                    Net::Window { upload: false } => {
                        window_moved = true;
                        continue;
                    }
                    Net::Data(chunk) if !chunk.is_empty() => {
                        let end = received + chunk.len();
                        assert_eq!(chunk, &data[received..end]);
                        received = end;
                        if received == data.len() {
                            out.send(Out::Close).unwrap();
                            stage = "closing";
                        }
                    }
                    Net::Closed(_) => break,
                    _ => continue,
                }
                until = tokio::time::Instant::now() + idle;
            }
            assert_eq!(received, data.len());
            assert_eq!(window_moved, !quic);
            assert!(sent.get().is_some());
            assert!(writes.progress(&sent) >= sent.get().copied());
        }
    }

    #[test]
    fn quic_bulk_progress_needs_both_stream_data_and_acknowledgements() {
        let start = Instant::now();
        let mut bulk = BulkWrite {
            request: Weak::new(), dial: Weak::new(), counters: (0, 0), later_writes: 0,
            checked: start, moved: start,
        };
        let at = |s| start + Duration::from_secs(s);
        bulk.observe(at(1), (12, 0));
        bulk.observe(at(2), (12, 3));
        assert_eq!(bulk.moved, start);
        bulk.observe(at(3), (30, 7));
        assert_eq!(bulk.moved, at(3));
        bulk.later_writes = 2;
        bulk.observe(at(4), (32, 9));
        assert_eq!(bulk.moved, at(3));
    }

    #[tokio::test]
    async fn performance_follows_the_real_carrier_and_the_ssh_side_channel() {
        let _one = one_at_a_time();
        let _recording = crate::performance::tests::recording_session();
        let history = Arc::new(network::Network::default());
        network::bind_core(history.clone());
        let server = MuxServer::new(true);
        let host = Host::new().await;
        *host.creds.lock().unwrap() = Some(server.creds(server.at.port()));

        for quic in [true, false] {
            let mut params = host.params();
            params.quic = quic;
            let (events, mut receive) = unbounded_channel();
            let out = spawn(params, Box::new(move |net| { let _ = events.send(net); }));
            let exchange = async {
                let mut echo = vec![];
                while let Some(net) = receive.recv().await {
                    match net {
                        Net::Connected { quic: actual, .. } => {
                            assert_eq!(actual.is_some(), quic);
                            out.send(Out::Bytes(b"terminal".to_vec(), Default::default())).unwrap();
                        }
                        Net::Data(data) => {
                            echo.extend(data);
                            if echo == b"terminal" { break; }
                        }
                        Net::Closed(_) => panic!("connection closed before the echo"),
                        _ => {}
                    }
                }
                assert_eq!(echo, b"terminal");
            };
            tokio::time::timeout(Duration::from_secs(10), exchange).await.unwrap();
            let sample: serde_json::Value = serde_json::from_str(&history.take(false)).unwrap();
            assert_eq!(sample["transport"], if quic { "quic" } else { "ssh" });
            assert_eq!(sample["route"], "system");
            assert_eq!(sample["ssh_route"], "system");
            assert_eq!(sample["mux_rx"], 8);
            assert_eq!(sample["mux_tx"], 8);
            assert_eq!(sample["rtt_us"].is_number(), quic);
            assert_eq!(sample["lost"].is_number(), quic);
            assert_eq!(sample["sent"].as_u64().unwrap_or_default() > 0, quic);
            out.send(Out::Close).unwrap();
            tokio::time::timeout(Duration::from_secs(5), async {
                while let Some(net) = receive.recv().await {
                    if matches!(net, Net::Closed(_)) { break; }
                }
            }).await.unwrap();
        }
    }

    #[tokio::test]
    async fn hosts_receive_distinct_quic_keys_and_redial_with_their_own() {
        let _one = one_at_a_time();
        let (first, second) = (Host::new().await, Host::new().await);
        let (a, b) = (MuxServer::new(true), MuxServer::new(true));
        *first.creds.lock().unwrap() = Some(a.creds(a.at.port()));
        *second.creds.lock().unwrap() = Some(b.creds(b.at.port()));

        async fn connect(host: &Host) {
            let told = Told::default();
            let (out, out_rx) = unbounded_channel();
            let deliver = |net| told.tell(net);
            let going = run(host.params(), out_rx, &deliver);
            tokio::pin!(going);
            let early = until(going.as_mut(), Duration::from_secs(10), || told.icons().is_some()).await;
            assert!(early.is_none(), "{early:?}");
            assert_eq!(told.connected(), Some(true));
            out.send(Out::Close).unwrap();
            ended(going.as_mut(), Duration::from_secs(5)).await.unwrap();
        }

        let key = |host: &Host| {
            host.commands.lock().unwrap().iter().rev()
                .find_map(|cmd| cmd.split_once("--client-key ").map(|(_, key)| key.to_owned()))
                .expect("client key sent over SSH")
        };
        connect(&first).await;
        connect(&second).await;
        let original = key(&first);
        assert_ne!(original, key(&second));
        connect(&first).await;
        assert_eq!(first.asked(), (1, 0));

        crate::quic::forget(&first.params());
        connect(&first).await;
        assert_ne!(original, key(&first));
        connect(&second).await;
        assert_eq!(second.asked(), (1, 0));
    }

    #[tokio::test]
    async fn a_host_with_quic_is_carried_over_it_and_reached_again_without_asking() {
        let _one = one_at_a_time();
        let server = MuxServer::new(true);
        let host = Host::new().await;
        *host.creds.lock().unwrap() = Some(server.creds(server.at.port()));
        let target = crate::quic::target(&host.params()).unwrap();

        for time in ["first", "again"] {
            let told = Told::default();
            let (out, out_rx) = unbounded_channel();
            let params = host.params();
            let deliver = |net| told.tell(net);
            let going = run(params, out_rx, &deliver);
            tokio::pin!(going);
            // Connected, and signed in over SSH beside it: the icons are
            // read there.
            let early = until(going.as_mut(), Duration::from_secs(10), || told.icons().is_some()).await;
            assert!(early.is_none(), "{time}: ended before it connected: {early:?}");
            assert_eq!(told.quic_path(), Some(crate::quic::Path::System), "{time}");
            out.send(Out::Bytes(b"over quic".to_vec(), Default::default())).unwrap();
            let early = until(going.as_mut(), Duration::from_secs(5), || told.data() == b"over quic").await;
            assert!(early.is_none(), "{time}: {early:?}");
            out.send(Out::Close).unwrap();
            assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client");
            assert!(crate::quic::has_ticket(&target), "{time}: what the server said is kept");
            // Asked over SSH the first time only, and the proxy never ran.
            assert_eq!(host.asked(), (1, 0), "{time}");
            assert_eq!(server.connections(), if time == "first" { 1 } else { 2 });
        }
        assert_eq!(host.logins.load(Ordering::SeqCst), 2, "each signed in over SSH beside QUIC");
    }

    /// A host whose addresses were edited is asked again over SSH, as on a
    /// first connection: a reconnect by what its server said before would
    /// still go by an address taken off it.
    #[tokio::test]
    async fn a_host_whose_addresses_were_edited_is_asked_again() {
        let _one = one_at_a_time();
        let server = MuxServer::new(true);
        let host = Host::new().await;
        *host.creds.lock().unwrap() = Some(server.creds(server.at.port()));
        for (others, asked) in [("localhost", 1), ("localhost", 1), ("", 2), ("", 2)] {
            let params = SshParams { other_addresses: vec![others.into()], ..host.params() };
            let told = Told::default();
            let (out, out_rx) = unbounded_channel();
            let deliver = |net| told.tell(net);
            let going = run(params, out_rx, &deliver);
            tokio::pin!(going);
            let early = until(going.as_mut(), Duration::from_secs(10), || told.connected().is_some()).await;
            assert!(early.is_none(), "{others:?}: {early:?}");
            assert_eq!(told.quic_path(), Some(crate::quic::Path::System), "{others:?}");
            assert_eq!(host.asked(), (asked, 0), "{others:?}");
            out.send(Out::Close).unwrap();
            assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client");
        }
    }

    /// A reconnect dialling by what the host said before is no connection
    /// once that is forgotten, with the host's key or as the app's own
    /// tailnet changed, though the dial gets through: with SSH out of reach
    /// too, there is none.
    #[tokio::test]
    async fn a_reconnect_by_what_is_forgotten_meanwhile_carries_nothing() {
        let _one = one_at_a_time();
        let _recording = crate::performance::tests::recording_session();
        let report = Arc::new(network::Network::default());
        network::bind_core(report.clone());
        let server = MuxServer::new(true);
        // No sshd listens there.
        let params = params(1, Some("SHA256:test".into()));
        let forgotten: [(&str, &dyn Fn()); 2] =
            [("the key", &|| crate::quic::forget(&params)), ("the tailnet", &crate::quic::tailnet_changed)];
        for (n, (what, forget)) in forgotten.into_iter().enumerate() {
            let path = Path::to(server.at);
            let target = crate::quic::target(&params).unwrap();
            server.keep_ticket(&target, path.at);
            path.cut.store(true, Ordering::SeqCst);
            let told = Told::default();
            let deliver = |net| told.tell(net);
            let (out, out_rx) = unbounded_channel();
            out.send(Out::Bytes(b"after it was forgotten".to_vec(), Default::default())).unwrap();
            let going = run(params.clone(), out_rx, &deliver);
            tokio::pin!(going);
            let early = runs_for(going.as_mut(), Duration::from_millis(100)).await;
            assert!(early.is_none(), "{what}: dialling still: {early:?}");

            forget();
            path.cut.store(false, Ordering::SeqCst);
            let why = ended(going.as_mut(), crate::quic::REDIAL_TIMEOUT + Duration::from_secs(5)).await;
            assert!(why.is_err(), "{what}: {why:?}");
            assert!(told.connected().is_none(), "{what}");
            assert_eq!(server.connections(), n + 1, "{what}: the dial got through");
            server.all_closed().await;
            assert!(!crate::quic::has_ticket(&target), "{what}");
            assert!(target.may_try(), "{what}: QUIC did not fail");
            // The performance report says QUIC was tried all the same.
            let said = report.take(false);
            assert!(said.contains(r#""kind":"quic_failed","detail":"other""#), "{what}: {said}");
        }
    }

    #[tokio::test]
    async fn where_quic_does_not_get_through_ssh_carries_it_and_quic_waits() {
        let _one = one_at_a_time();
        let server = MuxServer::new(true);
        let host = Host::new().await;
        // Nothing listens where the server says it does.
        let nowhere = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
        *host.creds.lock().unwrap() = Some(server.creds(nowhere));
        let target = crate::quic::target(&host.params()).unwrap();

        for time in ["first", "again"] {
            let told = Told::default();
            let (out, out_rx) = unbounded_channel();
            let deliver = |net| told.tell(net);
            let going = run(host.params(), out_rx, &deliver);
            tokio::pin!(going);
            let early = until(going.as_mut(), Duration::from_secs(10), || told.connected().is_some()).await;
            assert!(early.is_none(), "{time}: {early:?}");
            assert_eq!(told.connected(), Some(false), "{time}: over SSH");
            out.send(Out::Bytes(b"over ssh".to_vec(), Default::default())).unwrap();
            let early = until(going.as_mut(), Duration::from_secs(5), || told.data() == b"over ssh").await;
            assert!(early.is_none(), "{time}: {early:?}");
            if time == "first" {
                // The dial goes on beside it until its time is up; QUIC
                // then waits for this host.
                let early = until(going.as_mut(), Duration::from_secs(8), || !target.may_try()).await;
                assert!(early.is_none(), "{early:?}");
            }
            out.send(Out::Close).unwrap();
            assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client");
            // Asked the first time only: the second waits.
            assert_eq!(host.asked(), (1, if time == "first" { 1 } else { 2 }), "{time}");
        }
        assert!(!crate::quic::has_ticket(&target));
        assert_eq!(server.connections(), 0);
    }

    #[tokio::test]
    async fn a_host_without_its_mux_server_stays_on_ssh_and_is_asked_again() {
        let _one = one_at_a_time();
        let host = Host::new().await;
        let target = crate::quic::target(&host.params()).unwrap();
        for (time, quic) in [("first", true), ("again", true), ("turned off", false)] {
            let told = Told::default();
            let (out, out_rx) = unbounded_channel();
            let deliver = |net| told.tell(net);
            let going = run(SshParams { quic, ..host.params() }, out_rx, &deliver);
            tokio::pin!(going);
            let early = until(going.as_mut(), Duration::from_secs(10), || told.connected().is_some()).await;
            assert!(early.is_none(), "{time}: {early:?}");
            assert_eq!(told.connected(), Some(false), "{time}");
            out.send(Out::Close).unwrap();
            assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client");
            // A missing server says nothing against QUIC.
            assert!(target.may_try(), "{time}");
        }
        assert_eq!(host.asked(), (2, 3), "asked each time QUIC was on");
    }

    /// QUIC through the app's own tailnet node, by a stand-in for the node
    /// (`tailnet::stand_in`), which only unix systems have.
    #[cfg(unix)]
    mod tailnet_node {
        use super::*;

        /// The name and address in the tailnet a stand-in for the app's own
        /// node has the stand-in host by (`tailnet::stand_in`).
        const TAILNET_NAME: &str = "box.example.ts.net";
        const TAILNET_AT: &str = "100.100.1.2";

        /// The stand-in host, as reached through the app's own tailnet node,
        /// QUIC let go through the node.
        fn through_node(host: &Host) -> SshParams {
            SshParams {
                host: TAILNET_NAME.into(),
                quic_tailnet: true,
                ..host.params()
            }
        }

        /// A stand-in for the app's own node, its one machine the stand-in
        /// host.
        fn node_for(host: &Host) -> crate::tailnet::stand_in::InPlace {
            crate::tailnet::stand_in::put_in_place(TAILNET_NAME, TAILNET_AT.parse().unwrap(), host.port)
        }

        /// Connects with `params`, expecting QUIC to carry it; sends a line,
        /// sees it come back, and closes, within the times the first test
        /// allows.
        async fn connected_over_quic(params: &SshParams, time: &str) {
            let told = Told::default();
            let (out, out_rx) = unbounded_channel();
            let deliver = |net| told.tell(net);
            let going = run(params.clone(), out_rx, &deliver);
            tokio::pin!(going);
            let early = until(going.as_mut(), Duration::from_secs(10), || told.icons().is_some()).await;
            assert!(early.is_none(), "{time}: ended before it connected: {early:?}");
            assert_eq!(told.quic_path(), Some(crate::quic::Path::Tailnet { host: TAILNET_NAME.into() }), "{time}");
            out.send(Out::Bytes(b"over quic".to_vec(), Default::default())).unwrap();
            let early = until(going.as_mut(), Duration::from_secs(5), || told.data() == b"over quic").await;
            assert!(early.is_none(), "{time}: {early:?}");
            out.send(Out::Close).unwrap();
            assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client", "{time}");
        }

        /// Connects with `params`, expecting SSH to carry it; sends a line, sees
        /// it come back, waits up to `within` for `until_then` to hold while it
        /// is up, and closes.
        async fn connected_over_ssh(params: &SshParams, time: &str, within: Duration, until_then: impl Fn() -> bool) {
            let told = Told::default();
            let (out, out_rx) = unbounded_channel();
            let deliver = |net| told.tell(net);
            let going = run(params.clone(), out_rx, &deliver);
            tokio::pin!(going);
            let early = until(going.as_mut(), Duration::from_secs(10), || told.connected().is_some()).await;
            assert!(early.is_none(), "{time}: {early:?}");
            assert_eq!(told.connected(), Some(false), "{time}: over SSH");
            out.send(Out::Bytes(b"over ssh".to_vec(), Default::default())).unwrap();
            let early = until(going.as_mut(), Duration::from_secs(5), || told.data() == b"over ssh").await;
            assert!(early.is_none(), "{time}: {early:?}");
            let early = until(going.as_mut(), within, until_then).await;
            assert!(early.is_none(), "{time}: {early:?}");
            out.send(Out::Close).unwrap();
            assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client", "{time}");
        }

        /// Signed in through the app's own tailnet node, the host moves to QUIC
        /// through the node: its server, at the address it gave in the tailnet
        /// -- one no name of the host's is looked up for -- is reached by the
        /// node's datagrams alone, sent nowhere else; what it said is kept for
        /// that way, and the reconnect comes back through the node without
        /// asking over SSH.
        #[tokio::test]
        async fn through_the_app_s_tailnet_quic_goes_by_the_node_alone() {
            let _one = one_at_a_time();
            let _recording = crate::performance::tests::recording_session();
            let report = Arc::new(network::Network::default());
            network::bind_core(report.clone());
            let server = MuxServer::new(true);
            let host = Host::new().await;
            *host.creds.lock().unwrap() = Some(server.creds_at(TAILNET_AT, server.at.port()));
            let node = node_for(&host);
            let params = through_node(&host);
            let over = crate::quic::target(&params).unwrap();
            let through = over.through_tailnet(TAILNET_NAME).unwrap();
            for time in ["first", "again"] {
                connected_over_quic(&params, time).await;
                // As the performance report has it.
                let sample: serde_json::Value = serde_json::from_str(&report.take(false)).unwrap();
                assert_eq!(sample["transport"], "quic", "{time}");
                assert_eq!(sample["route"], "tailnet", "{time}");
                assert_eq!(sample["ssh_route"], "tailnet", "{time}");
                assert!(crate::quic::has_ticket(&through), "{time}: kept, for the way through the node");
                assert!(!crate::quic::has_ticket(&over), "{time}");
                assert_eq!(host.asked(), (1, 0), "{time}: asked over SSH the first time only");
                assert_eq!(server.connections(), if time == "first" { 1 } else { 2 });
            }
            // Signed in through the node each time, and every datagram went
            // through it, to the server alone.
            assert_eq!(node.dials.load(Ordering::SeqCst), 2);
            assert!(node.datagrams.load(Ordering::SeqCst) >= 4);
            assert_eq!(node.strays.load(Ordering::SeqCst), 0);
        }

        /// Through the app's tailnet with its own switch off, or with QUIC off
        /// altogether, the host stays on SSH through the node: QUIC is not
        /// asked for.
        #[tokio::test]
        async fn without_its_switch_a_host_through_the_app_s_tailnet_stays_on_ssh() {
            let _one = one_at_a_time();
            let server = MuxServer::new(true);
            let host = Host::new().await;
            *host.creds.lock().unwrap() = Some(server.creds_at(TAILNET_AT, server.at.port()));
            let node = node_for(&host);
            for (quic, quic_tailnet) in [(true, false), (false, true)] {
                let params = SshParams {
                    quic,
                    quic_tailnet,
                    ..through_node(&host)
                };
                connected_over_ssh(&params, &format!("{quic}, {quic_tailnet}"), Duration::ZERO, || true).await;
            }
            assert_eq!(host.asked(), (0, 2));
            assert_eq!(node.dials.load(Ordering::SeqCst), 2);
            assert_eq!(node.datagrams.load(Ordering::SeqCst), 0);
            assert_eq!(server.connections(), 0);
        }

        /// A node that turns UDP down leaves the host on SSH through the node,
        /// at once; QUIC through the node waits after failing, and QUIC over
        /// the phone's own network does not.
        #[tokio::test]
        async fn udp_the_node_turns_down_leaves_ssh_through_it_and_quic_through_it_waits() {
            let _one = one_at_a_time();
            let server = MuxServer::new(true);
            let host = Host::new().await;
            *host.creds.lock().unwrap() = Some(server.creds_at(TAILNET_AT, server.at.port()));
            let node = node_for(&host);
            node.refuse.store(true, Ordering::SeqCst);
            let params = through_node(&host);
            let over = crate::quic::target(&params).unwrap();
            let through = over.through_tailnet(TAILNET_NAME).unwrap();
            for time in ["first", "again"] {
                connected_over_ssh(&params, time, Duration::ZERO, || true).await;
                assert!(!through.may_try(), "{time}");
            }
            // Asked the first time only: the second waits.
            assert_eq!(host.asked(), (1, 2));
            assert!(over.may_try());
            assert_eq!((node.dials.load(Ordering::SeqCst), node.datagrams.load(Ordering::SeqCst)), (2, 0));
            assert_eq!(server.connections(), 0);
        }

        /// Signed in through a node made anew since the connection began -- the
        /// phone's network changed as the app reconnected -- QUIC that fails
        /// through it has failed: where the tailnet lets no UDP through, every
        /// change of network would have it tried all over.
        #[tokio::test]
        async fn quic_that_fails_through_the_node_made_anew_since_the_connection_began_waits() {
            let _one = one_at_a_time();
            let server = MuxServer::new(true);
            let host = Host::new().await;
            *host.creds.lock().unwrap() = Some(server.creds_at(TAILNET_AT, server.at.port()));
            let node = node_for(&host);
            node.refuse.store(true, Ordering::SeqCst);
            node.coming.store(true, Ordering::SeqCst);
            let params = through_node(&host);
            let through = crate::quic::target(&params).unwrap().through_tailnet(TAILNET_NAME).unwrap();
            let told = Told::default();
            let deliver = |net| told.tell(net);
            let (_out, out_rx) = unbounded_channel();
            let going = run(params, out_rx, &deliver);
            tokio::pin!(going);
            assert!(runs_for(going.as_mut(), Duration::from_millis(200)).await.is_none(), "waits for the node");

            node.restart();
            node.coming.store(false, Ordering::SeqCst);
            let early = until(going.as_mut(), Duration::from_secs(10), || told.connected().is_some()).await;
            assert!(early.is_none(), "{early:?}");
            assert_eq!(told.connected(), Some(false), "over SSH");
            assert!(!through.may_try());
            assert_eq!(crate::quic::failures(&through), 1);
        }

        /// Once UDP no longer gets through the node -- the tailnet's access
        /// rules -- a reconnect through it that QUIC does not answer is asked
        /// again over SSH through the node, which carries it after the head
        /// start; QUIC through the node then waits.
        #[tokio::test]
        async fn where_udp_through_the_node_is_cut_ssh_through_it_carries_and_quic_waits() {
            let _one = one_at_a_time();
            let server = MuxServer::new(true);
            let host = Host::new().await;
            *host.creds.lock().unwrap() = Some(server.creds_at(TAILNET_AT, server.at.port()));
            let node = node_for(&host);
            let params = through_node(&host);
            let over = crate::quic::target(&params).unwrap();
            let through = over.through_tailnet(TAILNET_NAME).unwrap();
            connected_over_quic(&params, "first").await;
            assert!(crate::quic::has_ticket(&through));

            node.cut.store(true, Ordering::SeqCst);
            // The dial goes on beside it until its time is up; QUIC through the
            // node then waits.
            connected_over_ssh(&params, "cut", Duration::from_secs(8), || !through.may_try()).await;
            assert_eq!(host.asked(), (2, 1), "asked again over SSH, whose proxy carried it");
            assert!(!crate::quic::has_ticket(&through));
            assert!(over.may_try());
            assert_eq!(node.strays.load(Ordering::SeqCst), 0);
        }

        /// A node made anew -- a network change -- ends QUIC through it at
        /// once, not after QUIC's idle timeout; and, as a network change, says
        /// nothing against QUIC once the server answered on it, however soon:
        /// what the server said is kept, and the reconnect goes through the
        /// node in its place without asking over SSH.
        #[tokio::test]
        async fn a_node_made_anew_ends_quic_through_it_at_once_and_the_reconnect_comes_back() {
            let _one = one_at_a_time();
            let server = MuxServer::new(true);
            let host = Host::new().await;
            let node = node_for(&host);
            let params = through_node(&host);
            let through = crate::quic::target(&params).unwrap().through_tailnet(TAILNET_NAME).unwrap();
            let at = SocketAddr::new(TAILNET_AT.parse().unwrap(), server.at.port());
            let identity = server.admit_client();
            // Just made: ended by itself so soon, it would count against QUIC.
            let carried = crate::quic::dial(identity, server.asked(at), through.clone(), the_cli())
                .await
                .unwrap();
            let told = Told::default();
            let deliver = |net| told.tell(net);
            let (out, out_rx) = unbounded_channel();
            let side = SideStart::Failed(anyhow!("ssh transport: Connection refused"));
            let going = carry(
                &params,
                &deliver,
                out_rx,
                Carrier::Quic(carried),
                side,
                None,
                Some(the_cli()),
            );
            tokio::pin!(going);
            out.send(Out::Bytes(b"hello".to_vec(), Default::default())).unwrap();
            let early = until(going.as_mut(), Duration::from_secs(5), || told.data() == b"hello").await;
            assert!(early.is_none(), "{early:?}");

            let restarted = tokio::time::Instant::now();
            node.restart();
            let why = ended(going.as_mut(), Duration::from_secs(5)).await.unwrap();
            assert!(restarted.elapsed() < Duration::from_secs(3), "ended at once: {:?}", restarted.elapsed());
            // Said as what it was: the server said nothing.
            assert_eq!(why, "the tailnet's node stopped");
            assert!(through.may_try());
            assert!(crate::quic::has_ticket(&through));
            connected_over_quic(&params, "again").await;
            assert_eq!(host.asked(), (0, 0), "back without asking over SSH");
            assert_eq!(server.connections(), 2);
        }

        /// A node made anew while QUIC is dialled through it, before the
        /// server answered, takes the dial with it; and, as SSH through the
        /// node in its place, QUIC through it may go at once: what failed
        /// was not QUIC.
        #[tokio::test]
        async fn a_node_made_anew_during_a_dial_through_it_does_not_count_against_quic() {
            let _one = one_at_a_time();
            let server = MuxServer::new(true);
            let host = Host::new().await;
            let node = node_for(&host);
            // Nothing gets through yet: the dial waits on.
            node.cut.store(true, Ordering::SeqCst);
            let params = through_node(&host);
            let through = crate::quic::target(&params).unwrap().through_tailnet(TAILNET_NAME).unwrap();
            let at = SocketAddr::new(TAILNET_AT.parse().unwrap(), server.at.port());
            let identity = server.admit_client();
            let dial = tokio::spawn(crate::quic::dial(
                identity,
                server.asked(at),
                through.clone(),
                the_cli(),
            ));
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert!(!dial.is_finished(), "still under way");

            node.restart();
            let Err(err) = dial.await.unwrap() else {
                panic!("connected with nothing through");
            };
            through.not_connected(failure_kind(&err));
            assert!(through.may_try());
            assert_eq!(crate::quic::failures(&through), 0);
            assert_eq!(node.strays.load(Ordering::SeqCst), 0);
        }

        /// A node made anew while the host is asked for QUIC through it -- the
        /// apps do so two seconds after the phone's network changed, as they
        /// reconnect -- takes the sign-in and the asking with it, whether it
        /// goes then or was on its way out since the sign-in: what failed was
        /// not QUIC, and the next connection, through the node in its place,
        /// goes over it.
        #[tokio::test]
        async fn a_node_made_anew_as_the_host_is_asked_does_not_count_against_quic() {
            for on_its_way_out in [false, true] {
                let _one = one_at_a_time();
                let server = MuxServer::new(true);
                let host = Host::new().await;
                *host.creds.lock().unwrap() = Some(server.creds_at(TAILNET_AT, server.at.port()));
                host.stall_login.store(true, Ordering::SeqCst);
                host.stall_creds.store(true, Ordering::SeqCst);
                let node = node_for(&host);
                let params = through_node(&host);
                let through = crate::quic::target(&params).unwrap().through_tailnet(TAILNET_NAME).unwrap();
                let told = Told::default();
                let deliver = |net| told.tell(net);
                let (_out, out_rx) = unbounded_channel();
                let going = run(params.clone(), out_rx, &deliver);
                tokio::pin!(going);
                tokio::select! {
                    early = going.as_mut() => panic!("{on_its_way_out}: {early:?}"),
                    () = host.login_asked.notified() => {}
                }
                if on_its_way_out {
                    node.going();
                }
                host.stall_login.store(false, Ordering::SeqCst);
                let early = until(going.as_mut(), Duration::from_secs(10), || host.asked().0 == 1).await;
                assert!(early.is_none(), "{on_its_way_out}: {early:?}");

                if !on_its_way_out {
                    node.going();
                }
                node.gone();
                let why = ended(going.as_mut(), Duration::from_secs(5)).await;
                assert!(why.is_err(), "{on_its_way_out}: the sign-in went with the node");
                assert!(told.connected().is_none(), "{on_its_way_out}");
                assert!(through.may_try(), "{on_its_way_out}");
                assert_eq!(crate::quic::failures(&through), 0, "{on_its_way_out}");
                host.stall_creds.store(false, Ordering::SeqCst);
                connected_over_quic(&params, "through the node in its place").await;
            }
        }

        /// A host's key forgotten while a reconnect dials through the node by
        /// what the host said under it: the dial gets through and carries
        /// nothing. The sign-in beside it goes on, and has the host asked
        /// again; what it says then is not kept either, as the next connection
        /// asks for its key first.
        #[tokio::test]
        async fn a_reconnect_by_what_is_forgotten_meanwhile_has_the_host_asked_again() {
            let _one = one_at_a_time();
            let server = MuxServer::new(true);
            let host = Host::new().await;
            *host.creds.lock().unwrap() = Some(server.creds_at(TAILNET_AT, server.at.port()));
            let node = node_for(&host);
            let params = through_node(&host);
            connected_over_quic(&params, "first").await;
            assert_eq!((server.connections(), host.asked()), (1, (1, 0)));
            server.all_closed().await;

            host.stall_login.store(true, Ordering::SeqCst);
            node.cut.store(true, Ordering::SeqCst);
            let told = Told::default();
            let deliver = |net| told.tell(net);
            let (out, out_rx) = unbounded_channel();
            let going = run(params.clone(), out_rx, &deliver);
            tokio::pin!(going);
            let early = runs_for(going.as_mut(), Duration::from_millis(100)).await;
            assert!(early.is_none(), "dialling still: {early:?}");
            crate::quic::forget(&params);
            node.cut.store(false, Ordering::SeqCst);
            let got_through = || server.connections() == 2 && server.open() == 0;
            let early = until(going.as_mut(), Duration::from_secs(5), got_through).await;
            assert!(early.is_none(), "signing in still: {early:?}");
            assert!(told.connected().is_none(), "the dial got through, and carries nothing");

            host.stall_login.store(false, Ordering::SeqCst);
            let early = until(going.as_mut(), Duration::from_secs(10), || told.connected().is_some()).await;
            assert!(early.is_none(), "{early:?}");
            assert_eq!(told.quic_path(), Some(crate::quic::Path::Tailnet { host: TAILNET_NAME.into() }));
            assert_eq!((server.connections(), host.asked()), (3, (2, 0)), "asked again");
            out.send(Out::Close).unwrap();
            assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client");
            assert!(crate::quic::redial(&crate::quic::target(&params).unwrap()).is_none());
        }

        /// A QUIC dial the node took with it is not counted where the
        /// connection hears of it: at once, or once the proxy got ahead of it.
        #[tokio::test]
        async fn a_dial_the_node_took_with_it_is_not_counted_by_the_connection() {
            for at_once in [true, false] {
                let _one = one_at_a_time();
                let server = MuxServer::new(true);
                let host = Host::new().await;
                *host.creds.lock().unwrap() = Some(server.creds_at(TAILNET_AT, server.at.port()));
                host.stall_creds.store(true, Ordering::SeqCst);
                let node = node_for(&host);
                let turned_down = if at_once { &node.refuse } else { &node.cut };
                turned_down.store(true, Ordering::SeqCst);
                let params = through_node(&host);
                let through = crate::quic::target(&params).unwrap().through_tailnet(TAILNET_NAME).unwrap();
                let told = Told::default();
                let deliver = |net| told.tell(net);
                let (_out, out_rx) = unbounded_channel();
                let going = run(params, out_rx, &deliver);
                tokio::pin!(going);
                let early = until(going.as_mut(), Duration::from_secs(10), || host.asked().0 == 1).await;
                assert!(early.is_none(), "{at_once}: {early:?}");
                node.going();
                host.stall_creds.store(false, Ordering::SeqCst);
                let early = until(going.as_mut(), Duration::from_secs(10), || told.connected().is_some()).await;
                assert!(early.is_none(), "{at_once}: {early:?}");
                assert_eq!(told.connected(), Some(false), "{at_once}: over SSH, while it lasts");
                if !at_once {
                    // The dial goes on until its time is up.
                    let early = runs_for(going.as_mut(), crate::quic::DIAL_TIMEOUT).await;
                    assert!(early.is_none(), "{early:?}");
                }
                assert!(through.may_try(), "{at_once}");
                assert_eq!(crate::quic::failures(&through), 0, "{at_once}");
            }
        }

        /// A node made anew just after QUIC connected through it, before the
        /// server had the time to say anything over it, says no more against
        /// QUIC than one made anew later: whether the connection ended with it
        /// or a look taken as the phone's network changed found it gone.
        #[tokio::test]
        async fn a_node_made_anew_before_the_server_answered_does_not_count_against_quic() {
            for looked in [false, true] {
                let _one = one_at_a_time();
                let server = MuxServer::new(false);
                let host = Host::new().await;
                let node = node_for(&host);
                let params = through_node(&host);
                let through = crate::quic::target(&params).unwrap().through_tailnet(TAILNET_NAME).unwrap();
                let at = SocketAddr::new(TAILNET_AT.parse().unwrap(), server.at.port());
                let identity = server.admit_client();
                let carried =
                    crate::quic::dial(identity, server.asked(at), through.clone(), the_cli())
                        .await
                        .unwrap();
                let told = Told::default();
                let deliver = |net| told.tell(net);
                let (out, out_rx) = unbounded_channel();
                let side = SideStart::Failed(anyhow!("ssh transport: Connection refused"));
                let going = carry(
                    &params,
                    &deliver,
                    out_rx,
                    Carrier::Quic(carried),
                    side,
                    None,
                    Some(the_cli()),
                );
                tokio::pin!(going);
                out.send(Out::Bytes(b"hello".to_vec(), Default::default())).unwrap();
                assert!(runs_for(going.as_mut(), Duration::from_millis(300)).await.is_none(), "{looked}");

                if looked {
                    // On its way out, with nothing through it any more.
                    node.cut.store(true, Ordering::SeqCst);
                    node.going();
                    out.send(Out::Probe).unwrap();
                } else {
                    node.restart();
                }
                let why = ended(going.as_mut(), PROBE_WAIT + Duration::from_secs(5)).await.unwrap();
                assert_eq!(why, if looked { "the connection dropped" } else { "the tailnet's node stopped" });
                assert!(told.data().is_empty(), "{looked}: never answered");
                assert!(through.may_try(), "{looked}");
                assert_eq!(crate::quic::failures(&through), 0, "{looked}");
                assert!(crate::quic::has_ticket(&through), "{looked}");
            }
        }

        /// A host that is not the tailnet's, reached by its name over the
        /// phone's own network, goes over QUIC while the app's own node is made
        /// anew: the name the sign-in has just gone by is looked up at once,
        /// not once the node can say it is none of its machines'.
        #[tokio::test]
        async fn a_host_that_is_not_the_tailnet_s_does_not_wait_for_the_node_made_anew() {
            let _one = one_at_a_time();
            let server = MuxServer::new(true);
            let host = Host::new().await;
            *host.creds.lock().unwrap() = Some(server.creds(server.at.port()));
            host.stall_creds.store(true, Ordering::SeqCst);
            let params = SshParams {
                host: "localhost".into(),
                quic_tailnet: true,
                ..host.params()
            };
            let told = Told::default();
            let deliver = |net| told.tell(net);
            let (out, out_rx) = unbounded_channel();
            let going = run(params.clone(), out_rx, &deliver);
            tokio::pin!(going);
            let early = until(going.as_mut(), Duration::from_secs(10), || host.asked().0 == 1).await;
            assert!(early.is_none(), "{early:?}");

            let _coming_in = crate::tailnet::stand_in::coming_in();
            host.stall_creds.store(false, Ordering::SeqCst);
            let early = until(going.as_mut(), Duration::from_secs(10), || told.connected().is_some()).await;
            assert!(early.is_none(), "{early:?}");
            assert_eq!(told.quic_path(), Some(crate::quic::Path::System));
            assert_eq!(host.asked(), (1, 0), "the proxy never ran");
            out.send(Out::Close).unwrap();
            assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client");
        }

        /// Through the node, only the node's going is let off: a connection the
        /// server ended as soon as it began counts against QUIC through the
        /// node, as it would over the phone's own network. The node is the one
        /// QUIC connected through, though it was made anew since the sign-in,
        /// or since the reconnect began.
        #[tokio::test]
        async fn through_the_node_one_the_server_ended_as_soon_as_it_began_counts_against_quic() {
            for reconnect in [false, true] {
                let _one = one_at_a_time();
                let server = MuxServer::new(true);
                let host = Host::new().await;
                let node = node_for(&host);
                let params = through_node(&host);
                let over = crate::quic::target(&params).unwrap();
                let through = over.through_tailnet(TAILNET_NAME).unwrap();
                let at = SocketAddr::new(TAILNET_AT.parse().unwrap(), server.at.port());
                let carried = if reconnect {
                    server.keep_ticket(&through, at);
                    let redial = crate::quic::redial(&over).expect("through the node");
                    node.restart();
                    redial.dial().await.unwrap()
                } else {
                    node.restart();
                    crate::quic::dial(
                        server.admit_client(),
                        server.asked(at),
                        through.clone(),
                        the_cli(),
                    )
                    .await
                    .unwrap()
                };
                let told = Told::default();
                let deliver = |net| told.tell(net);
                let (out, out_rx) = unbounded_channel();
                let side = SideStart::Failed(anyhow!("ssh transport: Connection refused"));
                let going = carry(
                    &params,
                    &deliver,
                    out_rx,
                    Carrier::Quic(carried),
                    side,
                    None,
                    Some(the_cli()),
                );
                tokio::pin!(going);
                out.send(Out::Bytes(b"hello".to_vec(), Default::default())).unwrap();
                let early = until(going.as_mut(), Duration::from_secs(5), || told.data() == b"hello").await;
                assert!(early.is_none(), "{reconnect}: {early:?}");
                server.close_all(thinkterm_quic::CLOSE_DONE);
                let why = ended(going.as_mut(), Duration::from_secs(5)).await.unwrap();
                assert_eq!(why, "the host's mux server closed the connection", "{reconnect}");
                assert!(!crate::quic::has_ticket(&through), "{reconnect}");
                assert!(!through.may_try(), "{reconnect}");
                // QUIC over the phone's own network does not wait for it.
                assert!(over.may_try(), "{reconnect}");
            }
        }

        /// A host whose last connection went over the phone's own network, by
        /// a way that no longer gets through, and that the sign-in now reaches
        /// through the app's own node: asked again over SSH at once -- not once
        /// the reconnect's head start is out -- it goes through the node, and
        /// what is kept is for that way.
        #[tokio::test]
        async fn a_host_reached_another_way_now_is_asked_again_and_goes_that_way() {
            let _one = one_at_a_time();
            let server = MuxServer::new(true);
            let path = Path::to(server.at);
            path.cut.store(true, Ordering::Release);
            let host = Host::new().await;
            *host.creds.lock().unwrap() = Some(server.creds_at(TAILNET_AT, server.at.port()));
            let node = node_for(&host);
            // At an address of the phone's own network too, which this one has
            // no way to: the sign-in goes through the node.
            let params = SshParams {
                other_addresses: vec!["192.0.2.7".into()],
                ..through_node(&host)
            };
            let over = crate::quic::target(&params).unwrap();
            server.keep_ticket(&over, path.at);
            // Slow last time: the reconnect gives QUIC its longest head start.
            crate::quic::set_ticket_rtt(&over, Duration::from_secs(1));
            let head_start = crate::quic::redial(&over).expect("over the phone's network").head_start;
            assert_eq!(head_start, crate::quic::REDIAL_TIMEOUT);
            let began = std::time::Instant::now();
            connected_over_quic(&params, "through the node").await;
            assert!(began.elapsed() < head_start, "asked again at once: {:?}", began.elapsed());
            assert_eq!(host.asked(), (1, 0));
            let through = over.through_tailnet(TAILNET_NAME).unwrap();
            assert!(crate::quic::has_ticket(&through));
            assert!(!crate::quic::has_ticket(&over));
            // The way given up on did not fail.
            assert!(over.may_try() && through.may_try());
            assert!(node.datagrams.load(Ordering::SeqCst) > 0);
        }
    }

    /// What a dial learns is not kept once the app's tailnet changed, or
    /// the host's key was forgotten, while it went on: a reconnect would
    /// otherwise come back by a way, or under a key, no longer so.
    #[tokio::test]
    async fn what_a_dial_learns_is_not_kept_once_what_it_began_under_changed() {
        let _one = one_at_a_time();
        let server = MuxServer::new(true);
        let params = params(1, Some("SHA256:test".into()));
        let changes: [&dyn Fn(); 2] = [&crate::quic::tailnet_changed, &|| crate::quic::forget(&params)];
        for (n, change) in changes.into_iter().enumerate() {
            let target = crate::quic::target(&params).unwrap();
            change();
            let identity = server.admit_client();
            let carried =
                crate::quic::dial(identity, server.asked(server.at), target.clone(), the_cli())
                    .await
                    .unwrap();
            assert!(!crate::quic::has_ticket(&target), "{n}");
            crate::quic::let_go(&carried);
            // One begun after it keeps what it learns.
            let target = crate::quic::target(&params).unwrap();
            let identity = server.admit_client();
            let carried =
                crate::quic::dial(identity, server.asked(server.at), target.clone(), the_cli())
                    .await
                    .unwrap();
            assert!(crate::quic::has_ticket(&target), "{n}");
            crate::quic::let_go(&carried);
        }

        // An unrelated host can still finish a dial and save its ticket.
        let other = SshParams { port: 2, ..params.clone() };
        let target = crate::quic::target(&other).unwrap();
        crate::quic::forget(&params);
        let identity = server.admit_client();
        let carried =
            crate::quic::dial(identity, server.asked(server.at), target.clone(), the_cli())
                .await
                .unwrap();
        assert!(crate::quic::redial(&target).is_some());
        crate::quic::let_go(&carried);
    }

    /// The connection over QUIC to `server`, at `at`, as made after signing
    /// in over SSH to the host on `port`.
    async fn carried(server: &MuxServer, at: SocketAddr, port: u16) -> crate::quic::Carried {
        let target = crate::quic::target(&params(port, Some("SHA256:test".into()))).unwrap();
        let identity = server.admit_client();
        crate::quic::dial(identity, server.asked(at), target, the_cli())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn how_the_server_ends_it_says_what_is_kept_and_whether_quic_waits() {
        // A port nothing answers on: the session beside QUIC is never up.
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let refused = || SideStart::Failed(anyhow!("ssh transport: Connection refused"));
        for (code, kept, waits) in [
            (thinkterm_quic::CLOSE_GOING_AWAY, false, false),
            (thinkterm_quic::CLOSE_REFUSED, false, false),
            (thinkterm_quic::CLOSE_TURNED_OFF, false, true),
            // Ended by itself as soon as it began.
            (thinkterm_quic::CLOSE_DONE, false, true),
        ] {
            let _one = one_at_a_time();
            let server = MuxServer::new(true);
            let carried = carried(&server, server.at, port).await;
            let target = carried.target.clone();
            // What the same server said the other way, through the app's own
            // node, kept since by another connection.
            let both_ways = SshParams { quic_tailnet: true, ..params(port, Some("SHA256:test".into())) };
            let other_way = crate::quic::target(&both_ways).unwrap().through_tailnet("127.0.0.1").unwrap();
            server.keep_ticket(&other_way, server.at);
            let told = Told::default();
            let deliver = |net| told.tell(net);
            let params = params(port, None);
            let (out, out_rx) = unbounded_channel();
            let going = carry(
                &params,
                &deliver,
                out_rx,
                Carrier::Quic(carried),
                refused(),
                None,
                Some(the_cli()),
            );
            tokio::pin!(going);
            out.send(Out::Bytes(b"hello".to_vec(), Default::default())).unwrap();
            let early = until(going.as_mut(), Duration::from_secs(5), || told.data() == b"hello").await;
            assert!(early.is_none(), "{code}: {early:?}");
            server.close_all(code);
            let why = ended(going.as_mut(), Duration::from_secs(5)).await.unwrap();
            assert_eq!(why, "the host's mux server closed the connection", "{code}");
            assert_eq!(crate::quic::has_ticket(&target), kept, "{code}: kept");
            assert_eq!(!target.may_try(), waits, "{code}: waits");
            // A server that went, or forgot the app's key, took what it said
            // either way with it.
            if matches!(code, thinkterm_quic::CLOSE_GOING_AWAY | thinkterm_quic::CLOSE_REFUSED) {
                assert!(!crate::quic::has_ticket(&other_way), "{code}: the other way's goes too");
            }
        }
    }

    #[tokio::test]
    async fn a_server_retiring_an_unused_stream_does_not_count_against_quic() {
        let _one = one_at_a_time();
        let server = MuxServer::new(false);
        for used in [false, true] {
            let mut session = carried(&server, server.at, 1).await;
            session.began = session.began.earlier(Duration::from_secs(60));
            if used {
                futures::AsyncWriteExt::write_all(&mut session.stream, b"hello").await.unwrap();
            }
            tokio::time::timeout(Duration::from_secs(5), async {
                while server.open() == 0 || (used && session.dialed.stream_progress().0 == 0) {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                server.close_all(thinkterm_quic::CLOSE_DONE);
                session.dialed.closed().await;
            }).await.unwrap();
            crate::quic::ended(&session.target, &session.dialed, session.began, false, crate::quic::Ended::Lost);
            assert_eq!(session.target.may_try(), !used);
            assert_eq!(crate::quic::redial(&session.target).is_some(), !used);
        }
    }

    #[tokio::test]
    async fn a_connection_let_go_of_soon_keeps_what_the_server_said() {
        let _one = one_at_a_time();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        // A server that has not said a thing yet.
        let server = MuxServer::new(false);
        let carried = carried(&server, server.at, port).await;
        let target = carried.target.clone();
        let told = Told::default();
        let deliver = |net| told.tell(net);
        let params = params(port, None);
        let (out, out_rx) = unbounded_channel();
        let side = SideStart::Failed(anyhow!("ssh transport: Connection refused"));
        let going = carry(
            &params,
            &deliver,
            out_rx,
            Carrier::Quic(carried),
            side,
            None,
            Some(the_cli()),
        );
        tokio::pin!(going);
        out.send(Out::Bytes(b"hello".to_vec(), Default::default())).unwrap();
        out.send(Out::Close).unwrap();
        assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client");
        assert!(target.may_try());
        assert!(crate::quic::redial(&target).is_some(), "dialed again next time without asking");
    }

    /// One the server never answered on, let go of once it lasted
    /// `SHORT_SESSION` -- timed from when it was made (`Carried::began`),
    /// before the core heard it was up -- counts against QUIC, so the dial
    /// after goes over SSH rather than over QUIC again.
    #[tokio::test]
    async fn one_never_answered_on_and_let_go_of_late_counts_against_quic() {
        let _one = one_at_a_time();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        // A server that does not answer.
        let server = MuxServer::new(false);
        let mut carried = carried(&server, server.at, port).await;
        // Made that long ago: no test waits so long.
        carried.began = carried.began.earlier(crate::quic::SHORT_SESSION);
        let target = carried.target.clone();
        let told = Told::default();
        let deliver = |net| told.tell(net);
        let params = params(port, None);
        let (out, out_rx) = unbounded_channel();
        let side = SideStart::Failed(anyhow!("ssh transport: Connection refused"));
        let going = carry(
            &params,
            &deliver,
            out_rx,
            Carrier::Quic(carried),
            side,
            None,
            Some(the_cli()),
        );
        tokio::pin!(going);
        out.send(Out::Bytes(b"hello".to_vec(), Default::default())).unwrap();
        out.send(Out::Close).unwrap();
        assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client");
        assert!(!target.may_try(), "QUIC waits");
    }

    /// A server's ping (it pings a client it has not heard from in a
    /// while), as a server that is there but answers nothing else sends,
    /// echoed back by the stand-in.
    fn a_ping() -> Vec<u8> {
        let mut ping = Vec::new();
        codec::Pdu::Ping(codec::Ping {}).encode(&mut ping, 0).unwrap();
        ping
    }

    /// The core gives up on a handshake the server does not answer
    /// (`Out::Unanswered`): QUIC waits, whatever came on it -- here only a
    /// ping -- however soon, and what the server said goes. Counted already
    /// as the core gave up (`quic::unanswered`), its end counts it no more.
    #[tokio::test]
    async fn a_handshake_given_up_on_over_quic_counts_against_it_whatever_pings_came() {
        for counted_first in [false, true] {
            let _one = one_at_a_time();
            let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
            let server = MuxServer::new(true);
            let carried = carried(&server, server.at, port).await;
            let target = carried.target.clone();
            let told = Told::default();
            let deliver = |net| told.tell(net);
            let params = params(port, None);
            let (out, out_rx) = unbounded_channel();
            let side = SideStart::Failed(anyhow!("ssh transport: Connection refused"));
            let going = carry(
                &params,
                &deliver,
                out_rx,
                Carrier::Quic(carried),
                side,
                None,
                Some(the_cli()),
            );
            tokio::pin!(going);
            let ping = a_ping();
            out.send(Out::Bytes(ping.clone(), Default::default())).unwrap();
            let early = until(going.as_mut(), Duration::from_secs(5), || told.data() == ping).await;
            assert!(early.is_none(), "{early:?}");
            if counted_first {
                crate::quic::unanswered(&params, target.path());
            }
            out.send(Out::Unanswered).unwrap();
            assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client");
            assert!(!target.may_try(), "QUIC waits");
            assert!(!crate::quic::has_ticket(&target), "and the server's word goes");
            assert_eq!(crate::quic::failures(&target), 1, "counted once");
        }
    }

    /// Let go of as it ends -- not given up on -- once it lasted, with
    /// only a ping heard on it: nothing against QUIC, as ever.
    #[tokio::test]
    async fn one_let_go_of_after_only_a_ping_says_nothing_against_quic() {
        let _one = one_at_a_time();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let server = MuxServer::new(true);
        let mut carried = carried(&server, server.at, port).await;
        carried.began = carried.began.earlier(crate::quic::SHORT_SESSION);
        let target = carried.target.clone();
        let told = Told::default();
        let deliver = |net| told.tell(net);
        let params = params(port, None);
        let (out, out_rx) = unbounded_channel();
        let side = SideStart::Failed(anyhow!("ssh transport: Connection refused"));
        let going = carry(
            &params,
            &deliver,
            out_rx,
            Carrier::Quic(carried),
            side,
            None,
            Some(the_cli()),
        );
        tokio::pin!(going);
        let ping = a_ping();
        out.send(Out::Bytes(ping.clone(), Default::default())).unwrap();
        let early = until(going.as_mut(), Duration::from_secs(5), || told.data() == ping).await;
        assert!(early.is_none(), "{early:?}");
        out.send(Out::Close).unwrap();
        assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client");
        assert!(target.may_try());
        assert!(crate::quic::redial(&target).is_some(), "dialed again next time without asking");
    }

    /// Let go of while its writes wait on a server that takes in nothing
    /// more -- the stream's window full -- it ends soon after all the same,
    /// not once the server reads again, which may be never: with the
    /// core's last word, here that the server did not answer, which
    /// counts against QUIC.
    #[tokio::test]
    async fn a_write_stuck_on_a_full_window_does_not_keep_a_connection_let_go_of() {
        let _one = one_at_a_time();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let server = MuxServer::deaf();
        let carried = carried(&server, server.at, port).await;
        let target = carried.target.clone();
        let told = Told::default();
        let deliver = |net| told.tell(net);
        let params = params(port, None);
        let (out, out_rx) = unbounded_channel();
        let side = SideStart::Failed(anyhow!("ssh transport: Connection refused"));
        let going = carry(
            &params,
            &deliver,
            out_rx,
            Carrier::Quic(carried),
            side,
            None,
            Some(the_cli()),
        );
        tokio::pin!(going);
        // Four times the most a stream may have in flight unread.
        for _ in 0..256 {
            out.send(Out::Bytes(vec![0; 64 * 1024], Default::default())).unwrap();
        }
        assert!(runs_for(going.as_mut(), Duration::from_secs(1)).await.is_none(), "written as far as it goes");
        // As the link lets go (`SshLink::let_go`): its last word, then
        // its sender dropped.
        out.send(Out::Unanswered).unwrap();
        drop(out);
        let let_go = tokio::time::Instant::now();
        let why = ended(going.as_mut(), LET_GO_WRITE + Duration::from_secs(3)).await.unwrap();
        assert_eq!(why, "closed by the client");
        assert!(let_go.elapsed() >= LET_GO_WRITE, "the write had its grace");
        assert!(!target.may_try(), "QUIC waits");
        assert_eq!(crate::quic::failures(&target), 1);
    }

    /// While the core holds on to it, a write waits as long as it takes.
    #[tokio::test]
    async fn a_write_waits_on_a_full_window_while_the_connection_is_held() {
        let _one = one_at_a_time();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let server = MuxServer::deaf();
        let carried = carried(&server, server.at, port).await;
        let told = Told::default();
        let deliver = |net| told.tell(net);
        let params = params(port, None);
        let (out, out_rx) = unbounded_channel();
        let side = SideStart::Failed(anyhow!("ssh transport: Connection refused"));
        let going = carry(
            &params,
            &deliver,
            out_rx,
            Carrier::Quic(carried),
            side,
            None,
            Some(the_cli()),
        );
        tokio::pin!(going);
        for _ in 0..256 {
            out.send(Out::Bytes(vec![0; 64 * 1024], Default::default())).unwrap();
        }
        let waited = runs_for(going.as_mut(), LET_GO_WRITE + Duration::from_secs(1)).await;
        assert!(waited.is_none(), "{waited:?}");
        drop(out);
    }

    #[tokio::test]
    async fn a_path_gone_quiet_is_found_out_by_a_probe() {
        let _one = one_at_a_time();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let server = MuxServer::new(true);
        let path = Path::to(server.at);
        let carried = carried(&server, path.at, port).await;
        let target = carried.target.clone();
        let told = Told::default();
        let deliver = |net| told.tell(net);
        let params = params(port, None);
        let (out, out_rx) = unbounded_channel();
        let side = SideStart::Failed(anyhow!("ssh transport: Connection refused"));
        let going = carry(
            &params,
            &deliver,
            out_rx,
            Carrier::Quic(carried),
            side,
            None,
            Some(the_cli()),
        );
        tokio::pin!(going);
        out.send(Out::Bytes(b"hello".to_vec(), Default::default())).unwrap();
        let early = until(going.as_mut(), Duration::from_secs(5), || told.data() == b"hello").await;
        assert!(early.is_none(), "{early:?}");
        // While the path carries, a probe finds the connection there.
        out.send(Out::Probe).unwrap();
        let early = runs_for(going.as_mut(), PROBE_WAIT + Duration::from_secs(1)).await;
        assert!(early.is_none(), "{early:?}");
        path.cut.store(true, Ordering::Release);
        out.send(Out::Probe).unwrap();
        let why = ended(going.as_mut(), PROBE_WAIT + Duration::from_secs(3)).await.unwrap();
        assert_eq!(why, "the connection dropped");
        // The network took it, not QUIC: no wait, and the server is dialed
        // again next time.
        assert!(target.may_try());
        assert!(crate::quic::redial(&target).is_some());
    }

    #[tokio::test]
    async fn the_session_beside_quic_is_signed_in_to_again_once_lost() {
        let _one = one_at_a_time();
        let server = MuxServer::new(true);
        let host = Host::new().await;
        *host.creds.lock().unwrap() = Some(server.creds(server.at.port()));
        let told = Told::default();
        let (out, out_rx) = unbounded_channel();
        let deliver = |net| told.tell(net);
        let going = run(host.params(), out_rx, &deliver);
        tokio::pin!(going);
        let early = until(going.as_mut(), Duration::from_secs(10), || told.icons().is_some()).await;
        assert!(early.is_none(), "{early:?}");
        assert_eq!(told.connected(), Some(true));
        // The stand-in's answer is no icons file, read over the session.
        let read = told.icons().unwrap().unwrap_err();
        assert!(!read.contains("beside QUIC"), "{read}");
        assert_eq!(host.logins.load(Ordering::SeqCst), 1);

        host.cut();
        let early = until(going.as_mut(), SIDE_CHECK + Duration::from_secs(5), || {
            host.logins.load(Ordering::SeqCst) == 2
        })
        .await;
        assert!(early.is_none(), "QUIC goes on without the session: {early:?}");
        // And carries as before.
        out.send(Out::Bytes(b"still here".to_vec(), Default::default())).unwrap();
        let early = until(going.as_mut(), Duration::from_secs(5), || told.data() == b"still here").await;
        assert!(early.is_none(), "{early:?}");
        out.send(Out::Close).unwrap();
        assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client");
    }

    #[tokio::test]
    async fn a_session_beside_quic_that_cannot_be_had_says_why() {
        let _one = one_at_a_time();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let server = MuxServer::new(true);
        for said in ["ssh transport: Connection refused", "the host refused the login"] {
            let carried = carried(&server, server.at, port).await;
            let told = Told::default();
            let deliver = |net| told.tell(net);
            let params = params(port, None);
            let (out, out_rx) = unbounded_channel();
            let side = SideStart::Failed(anyhow!("{said}"));
            let going = carry(
                &params,
                &deliver,
                out_rx,
                Carrier::Quic(carried),
                side,
                None,
                Some(the_cli()),
            );
            tokio::pin!(going);
            // Asked for at once: too soon after the sign-in that failed, or
            // one that would fail again.
            let early = until(going.as_mut(), Duration::from_secs(5), || told.icons().is_some()).await;
            assert!(early.is_none(), "{early:?}");
            let why = told.icons().unwrap().unwrap_err();
            assert!(why.contains("the SSH session beside QUIC") && why.contains(said), "{why}");
            out.send(Out::Upload { draft: false, id: 7, name: "notes.txt".into(), path: "/nonexistent/notes.txt".into() }).unwrap();
            let early = until(going.as_mut(), Duration::from_secs(5), || told.uploaded(7).is_some()).await;
            assert!(early.is_none(), "{early:?}");
            let why = told.uploaded(7).unwrap().unwrap_err();
            assert!(why.contains("the SSH session beside QUIC"), "{why}");
            out.send(Out::Close).unwrap();
            assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client");
        }
    }

    #[test]
    fn what_a_sign_in_beside_quic_failed_of_says_what_comes_next() {
        // Tried again only once something asks, or not at all.
        assert!(!fails_again(&anyhow!("ssh transport: Connection refused")));
        assert!(fails_again(&anyhow!("signing in to the host: the host refused the login for someone")));
        assert!(fails_again(&anyhow!("security key auth: cancelled")));
        assert!(!fails_again(&anyhow!("the connection to the host closed while signing in")));
        // The host's key ends the connection.
        let changed = anyhow!("the host's key changed: expected SHA256:one, got SHA256:two").context("ssh transport");
        assert!(key_refused(&changed));
        assert!(key_refused(&anyhow!("host key approval required before authentication").context("ssh transport")));
        assert!(!key_refused(&anyhow!("the host refused the login for someone")));
    }

    #[tokio::test]
    async fn a_host_key_that_changed_ends_a_reconnect_over_quic_as_over_ssh() {
        let _one = one_at_a_time();
        let server = MuxServer::new(true);
        let host = Host::new().await;
        *host.creds.lock().unwrap() = Some(server.creds(server.at.port()));
        let target = crate::quic::target(&host.params()).unwrap();
        {
            let told = Told::default();
            let (out, out_rx) = unbounded_channel();
            let deliver = |net| told.tell(net);
            let going = run(host.params(), out_rx, &deliver);
            tokio::pin!(going);
            let early = until(going.as_mut(), Duration::from_secs(10), || told.icons().is_some()).await;
            assert!(early.is_none(), "{early:?}");
            assert_eq!(told.connected(), Some(true));
            out.send(Out::Close).unwrap();
            assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client");
        }
        assert!(crate::quic::has_ticket(&target));

        // Another key approved since, not the one the host shows: what the
        // server said under the old one is not dialed with, and goes; the
        // sign-in stops at the key.
        let elsewhere = SshParams {
            known_host: Some("SHA256:not-the-key-the-host-shows".into()),
            ..host.params()
        };
        let before = server.connections();
        let told = Told::default();
        let (_out, out_rx) = unbounded_channel();
        let deliver = |net| told.tell(net);
        let err = ended(std::pin::pin!(run(elsewhere.clone(), out_rx, &deliver)), Duration::from_secs(10)).await.unwrap_err();
        assert!(format!("{err:#}").contains("the host's key changed"), "{err:#}");
        told.assert_changed_key(&host);
        assert_eq!(told.connected(), None);
        assert_eq!(server.connections(), before, "no QUIC with what was said under the old key");
        assert!(!crate::quic::has_ticket(&target));

        // What was said under the key approved now, which the host no longer
        // shows: the reconnect dials QUIC at once, and the sign-in beside it
        // stops at the key.
        let approved = crate::quic::target(&elsewhere).unwrap();
        server.keep_ticket(&approved, server.at);
        assert!(crate::quic::redial(&approved).is_some());
        let told = Told::default();
        let (_out, out_rx) = unbounded_channel();
        let deliver = |net| told.tell(net);
        let err = ended(std::pin::pin!(run(elsewhere.clone(), out_rx, &deliver)), Duration::from_secs(10)).await.unwrap_err();
        assert!(format!("{err:#}").contains("the host's key changed"), "{err:#}");
        told.assert_changed_key(&host);
        // QUIC does not go on without it, and nothing is kept to come back
        // without SSH: the next connection signs in first. QUIC itself is
        // not held against the host.
        let mut waited = Duration::ZERO;
        while server.open() > 0 && waited < Duration::from_secs(3) {
            tokio::time::sleep(Duration::from_millis(20)).await;
            waited += Duration::from_millis(20);
        }
        assert_eq!(server.open(), 0);
        assert!(!crate::quic::has_ticket(&approved));
        assert!(approved.may_try());
        // And stops at the key before it connects, as one over SSH does.
        let before = server.connections();
        let told = Told::default();
        let (_out, out_rx) = unbounded_channel();
        let deliver = |net| told.tell(net);
        let err = ended(std::pin::pin!(run(elsewhere, out_rx, &deliver)), Duration::from_secs(10)).await.unwrap_err();
        assert!(format!("{err:#}").contains("the host's key changed"), "{err:#}");
        told.assert_changed_key(&host);
        assert_eq!(told.connected(), None);
        assert_eq!(server.connections(), before);
    }

    #[tokio::test]
    async fn a_host_key_that_changed_ends_a_reconnect_before_quic_answers() {
        let _one = one_at_a_time();
        let server = MuxServer::new(true);
        let path = Path::to(server.at);
        let host = Host::new().await;
        // What the server said under the key approved, which the host no
        // longer shows.
        let approved = SshParams {
            known_host: Some("SHA256:not-the-key-the-host-shows".into()),
            ..host.params()
        };
        let target = crate::quic::target(&approved).unwrap();
        server.keep_ticket(&target, path.at);
        assert!(crate::quic::redial(&target).is_some());

        // QUIC no longer gets through either: the sign-in beside the
        // reconnect stops at the key while QUIC is still being dialled.
        path.cut.store(true, Ordering::Release);
        let told = Told::default();
        let (_out, out_rx) = unbounded_channel();
        let deliver = |net| told.tell(net);
        let err = ended(std::pin::pin!(run(approved, out_rx, &deliver)), Duration::from_secs(5)).await.unwrap_err();
        assert!(format!("{err:#}").contains("the host's key changed"), "{err:#}");
        told.assert_changed_key(&host);
        assert_eq!(told.connected(), None);
        assert!(!crate::quic::has_ticket(&target));
        assert!(target.may_try());
    }

    /// A host's key forgotten with no connection open to it -- in the host
    /// list -- comes to the core as a connection that begins with no key
    /// approved: what the server said under the key goes then, so that the
    /// same key approved again signs in over SSH and asks the server again.
    #[tokio::test]
    async fn a_key_forgotten_with_no_connection_open_brings_back_nothing_said_under_it() {
        let _one = one_at_a_time();
        let server = MuxServer::new(true);
        let host = Host::new().await;
        *host.creds.lock().unwrap() = Some(server.creds(server.at.port()));
        let target = crate::quic::target(&host.params()).unwrap();
        for time in ["first", "approved again"] {
            let told = Told::default();
            let (out, out_rx) = unbounded_channel();
            let deliver = |net| told.tell(net);
            let going = run(host.params(), out_rx, &deliver);
            tokio::pin!(going);
            let early = until(going.as_mut(), Duration::from_secs(10), || told.icons().is_some()).await;
            assert!(early.is_none(), "{time}: {early:?}");
            assert_eq!(told.connected(), Some(true), "{time}: over QUIC");
            out.send(Out::Close).unwrap();
            assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client", "{time}");
            assert!(crate::quic::has_ticket(&target), "{time}");
            if time == "first" {
                // Forgotten: the next connection stops at the host's key.
                let forgotten = SshParams { known_host: None, ..host.params() };
                let before = server.connections();
                let told = Told::default();
                let (_out, out_rx) = unbounded_channel();
                let deliver = |net| told.tell(net);
                let err = ended(std::pin::pin!(run(forgotten, out_rx, &deliver)), Duration::from_secs(10)).await.unwrap_err();
                assert!(format!("{err:#}").contains("host key approval required"), "{err:#}");
                assert_eq!(server.connections(), before);
                assert!(!crate::quic::has_ticket(&target));
                assert!(crate::quic::redial(&crate::quic::target(&host.params()).unwrap()).is_none());
            }
        }
        assert_eq!(host.asked(), (2, 0), "asked over SSH each time");
    }

    #[test]
    fn a_security_key_file_under_a_passphrase_waits_for_someone_too() {
        // thinkterm-security-key's own fixture: an sk-ssh-ed25519 file under
        // the passphrase "correct horse", its public key and key handle
        // made up. A security key's file holds no secret. Its BEGIN and END
        // lines are made at run time, as a key block written out in the
        // source reads as key material to the privacy check.
        const BODY: &str = "b3BlbnNzaC1rZXktdjEAAAAACmFlczI1Ni1jdHIAAAAGYmNyeXB0AAAAGAAAABC4DBhc3O
Pn1ihfc7b3PjrHAAAAEAAAAAEAAABKAAAAGnNrLXNzaC1lZDI1NTE5QG9wZW5zc2guY29t
AAAAIAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gAAAABHNzaDoAAACgtrtjc8
kDQLEs1T8JaT89bIqmLEDwNc8/T+XWdA8GsNIHgASUjaYZ25IPzXl7g7RobjwC1RCyhTbA
6BrmhHOJ6ZOWOx/xdz2dFc2M45Z9y2OMAzrEL/U9z89z0BCUJi2lCvbti3pcw8HjlRZKMz
R6Wi6lB3DI9Rush1LhCROY/5tuATnkz/V7mfPozLtIhuOHJfaZ83zM9L5b5XeSwkQsoQ==
";
        let pem = format!("-----BEGIN OPENSSH {}-----\n{BODY}-----END OPENSSH {0}-----\n", "PRIVATE KEY");
        for passphrase in [Some("correct horse".to_string()), None] {
            assert!(needs_someone(&Auth::KeyPem { pem: pem.clone(), passphrase }));
        }
        let key = russh::keys::PrivateKey::random(
            &mut crate::SysRng(ring::rand::SystemRandom::new()),
            russh::keys::Algorithm::Ed25519,
        )
        .unwrap();
        let ordinary = key.to_openssh(russh::keys::ssh_key::LineEnding::LF).unwrap().to_string();
        assert!(!needs_someone(&Auth::KeyPem { pem: ordinary, passphrase: None }));
        assert!(!needs_someone(&Auth::Password("test-secret".into())));
    }

    #[tokio::test(start_paused = true)]
    async fn ssh_shutdown_does_not_wait_forever_on_a_full_queue() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        tx.send("data").await.unwrap();
        let start = tokio::time::Instant::now();
        tokio::time::timeout(LET_GO_WRITE, finish_ssh(tx.send("disconnect"))).await.unwrap();
        assert!(start.elapsed() >= Duration::from_secs(1));
        assert_eq!(rx.recv().await, Some("data"));
        finish_ssh(tx.send("disconnect")).await;
        assert_eq!(rx.recv().await, Some("disconnect"));
    }

    #[tokio::test]
    async fn a_silent_chat_start_expires_without_cutting_a_working_terminal_or_an_idle_chat() {
        let host = Host::new().await;
        let mut params = host.params();
        params.quic = false;
        let told = Told::default();
        let (out, out_rx) = unbounded_channel();
        let deliver = |net| told.tell(net);
        let going = run(params, out_rx, &deliver);
        tokio::pin!(going);
        let early = until(going.as_mut(), Duration::from_secs(10), || told.connected().is_some()).await;
        assert!(early.is_none(), "{early:?}");
        for generation in 1..=4 {
            out.send(Out::ChatOpen { pane: generation as u32, generation }).unwrap();
        }
        out.send(Out::ChatLine { generation: 1, line: "welcome\n{}".into() }).unwrap();
        out.send(Out::ChatLine { generation: 2, line: r#"{"ev":"loading","wait":"turn"}"#.into() }).unwrap();
        out.send(Out::ChatLine { generation: 3, line: r#"{"ev":"error","message":"example"}"#.into() }).unwrap();
        let early = until(going.as_mut(), Duration::from_secs(5), || {
            told.chat_lines(1) == 2 && told.chat_lines(2) == 1 && told.chat_lines(3) == 1
        }).await;
        assert!(early.is_none(), "{early:?}");
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(20)).await;
        out.send(Out::ChatLine { generation: 4, line: r#"{"ev":"conversation","id":"example"}"#.into() }).unwrap();
        tokio::time::resume();
        let early = until(going.as_mut(), Duration::from_secs(5), || told.chat_lines(4) == 1 || told.chat_ended(4).is_some()).await;
        assert!(early.is_none(), "{early:?}");
        assert_eq!(told.chat_ended(4), None, "a bridge may still be starting after 20 seconds");
        assert_eq!(told.chat_lines(4), 1);
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(180)).await;
        let early = until(going.as_mut(), Duration::from_secs(2), || told.chat_ended(1).is_some()).await;
        assert!(early.is_none(), "{early:?}");
        assert!(told.chat_ended(1).unwrap().contains("timed out"));
        assert_eq!(told.chat_ended(2), None);
        assert_eq!(told.chat_ended(3), None);
        assert_eq!(told.chat_ended(4), None);
        tokio::time::resume();
        out.send(Out::Bytes(b"still here".to_vec(), Default::default())).unwrap();
        let early = until(going.as_mut(), Duration::from_secs(5), || told.data() == b"still here").await;
        assert!(early.is_none(), "{early:?}");
        out.send(Out::Close).unwrap();
        assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client");
    }

    #[tokio::test]
    async fn a_channel_that_finds_the_session_beside_quic_ended_waits_for_the_next() {
        let _one = one_at_a_time();
        let server = MuxServer::new(true);
        let host = Host::new().await;
        *host.creds.lock().unwrap() = Some(server.creds(server.at.port()));
        let told = Told::default();
        let (out, out_rx) = unbounded_channel();
        let deliver = |net| told.tell(net);
        let going = run(host.params(), out_rx, &deliver);
        tokio::pin!(going);
        let early = until(going.as_mut(), Duration::from_secs(10), || told.icons().is_some()).await;
        assert!(early.is_none(), "{early:?}");
        assert_eq!(told.connected(), Some(true));
        // The session beside QUIC ends, and a chat asks for it before the
        // next look at it (`SIDE_CHECK`): it opens on the next one.
        host.cut();
        tokio::time::sleep(Duration::from_millis(100)).await;
        out.send(Out::ChatOpen { pane: 1, generation: 1 }).unwrap();
        out.send(Out::ChatLine { generation: 1, line: "{}".into() }).unwrap();
        let early = until(going.as_mut(), Duration::from_secs(3), || told.chat_lines(1) == 1).await;
        assert!(early.is_none(), "{early:?}");
        assert_eq!(told.chat_ended(1), None);
        assert_eq!(host.logins.load(Ordering::SeqCst), 2);
        out.send(Out::Close).unwrap();
        assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client");
    }

    #[tokio::test]
    async fn an_upload_on_a_session_beside_quic_that_stopped_answering_ends_with_it() {
        let _one = one_at_a_time();
        let server = MuxServer::new(true);
        let host = Host::new().await;
        *host.creds.lock().unwrap() = Some(server.creds(server.at.port()));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        let size = 256 * 1024;
        std::fs::write(&path, vec![b'x'; size]).unwrap();
        let told = Told::default();
        let (out, out_rx) = unbounded_channel();
        let deliver = |net| told.tell(net);
        let going = run(host.params(), out_rx, &deliver);
        tokio::pin!(going);
        let early = until(going.as_mut(), Duration::from_secs(10), || told.icons().is_some()).await;
        assert!(early.is_none(), "{early:?}");
        // All of the file goes; the host says nothing of it.
        let name = "notes.txt".to_string();
        out.send(Out::Upload { draft: false, id: 7, name, path: path.to_string_lossy().into() }).unwrap();
        let all = Some((size as u64, size as u64));
        let early = until(going.as_mut(), Duration::from_secs(5), || told.upload_sent(7) == all).await;
        assert!(early.is_none(), "{early:?}");
        // Then the session beside QUIC stops answering, as the phone's
        // network changes: once found out -- an upload under way has its
        // look wait `UPLOAD_STILL` -- the upload ends with it.
        host.quieten();
        out.send(Out::Probe).unwrap();
        let within = UPLOAD_STILL + PROBE_WAIT + Duration::from_secs(5);
        let early = until(going.as_mut(), within, || told.uploaded(7).is_some()).await;
        assert!(early.is_none(), "QUIC goes on without the session: {early:?}");
        assert_eq!(told.uploaded(7), Some(Err(SIDE_LOST.to_string())));
        out.send(Out::Close).unwrap();
        assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client");
    }

    #[tokio::test]
    async fn a_sign_in_the_network_cut_off_is_not_taken_for_a_refused_login() {
        let host = Host::new().await;
        host.stall_login.store(true, Ordering::SeqCst);
        let params = host.params();
        let deliver = |_: Net| {};
        let signing = signed_in(&params, &deliver);
        tokio::pin!(signing);
        tokio::select! {
            _ = &mut signing => panic!("the sign-in ended before the host was asked"),
            () = host.login_asked.notified() => {}
        }
        host.cut();
        let err = match tokio::time::timeout(Duration::from_secs(5), signing).await {
            Ok(Err(err)) => err,
            Ok(Ok(_)) => panic!("signed in"),
            Err(_) => panic!("no end in time"),
        };
        assert_eq!(format!("{err:#}"), "the connection to the host closed while signing in");
        assert!(!fails_again(&err));
    }

    #[tokio::test]
    async fn what_ran_on_a_session_beside_quic_that_was_lost_ends_with_it_or_opens_again() {
        let _one = one_at_a_time();
        let server = MuxServer::new(true);
        let host = Host::new().await;
        *host.creds.lock().unwrap() = Some(server.creds(server.at.port()));
        let told = Told::default();
        let (out, out_rx) = unbounded_channel();
        let deliver = |net| told.tell(net);
        let going = run(host.params(), out_rx, &deliver);
        tokio::pin!(going);
        let early = until(going.as_mut(), Duration::from_secs(10), || told.icons().is_some()).await;
        assert!(early.is_none(), "{early:?}");
        assert_eq!(told.connected(), Some(true));

        // A chat and the server status page, each on a channel the host
        // holds open.
        out.send(Out::ChatOpen { pane: 1, generation: 1 }).unwrap();
        out.send(Out::ChatLine { generation: 1, line: "{}".into() }).unwrap();
        let watch = "hold the server status".to_string();
        out.send(Out::MonitorOpen {
            generation: 7,
            watch: Watch::Command(watch),
        })
        .unwrap();
        let early = until(going.as_mut(), Duration::from_secs(6), || {
            told.chat_lines(1) == 1 && told.monitor_opened(7) == 1
        })
        .await;
        assert!(early.is_none(), "{early:?}");

        // The phone's network changes, and the session beside QUIC stops
        // answering: the chat ends with it, to be opened again; the page
        // opens again on the next session by itself.
        host.quieten();
        out.send(Out::Probe).unwrap();
        let early = until(going.as_mut(), PROBE_WAIT + Duration::from_secs(5), || {
            told.chat_ended(1).is_some() && told.monitor_opened(7) == 2
        })
        .await;
        assert!(early.is_none(), "QUIC goes on without the session: {early:?}");
        assert_eq!(told.chat_ended(1).as_deref(), Some(SIDE_LOST));
        assert_eq!(told.monitor_ended(7), None);
        assert_eq!(host.logins.load(Ordering::SeqCst), 2);
        out.send(Out::Bytes(b"still here".to_vec(), Default::default())).unwrap();
        let early = until(going.as_mut(), Duration::from_secs(4), || told.data().ends_with(b"still here")).await;
        assert!(early.is_none(), "{early:?}");
        out.send(Out::Close).unwrap();
        assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client");
    }

    #[tokio::test]
    async fn a_session_beside_quic_gone_quiet_is_found_out_by_a_channel_that_does_not_open() {
        let _one = one_at_a_time();
        let server = MuxServer::new(true);
        let host = Host::new().await;
        *host.creds.lock().unwrap() = Some(server.creds(server.at.port()));
        let told = Told::default();
        let (out, out_rx) = unbounded_channel();
        let deliver = |net| told.tell(net);
        // No keepalive (`params`): nothing else would find it out.
        let going = run(host.params(), out_rx, &deliver);
        tokio::pin!(going);
        let early = until(going.as_mut(), Duration::from_secs(10), || told.icons().is_some()).await;
        assert!(early.is_none(), "{early:?}");
        assert_eq!(told.connected(), Some(true));

        host.quieten();
        out.send(Out::ChatOpen { pane: 1, generation: 1 }).unwrap();
        let early = until(going.as_mut(), STEP + PROBE_WAIT + Duration::from_secs(10), || {
            host.logins.load(Ordering::SeqCst) == 2
        })
        .await;
        assert!(early.is_none(), "QUIC goes on without the session: {early:?}");
        let why = told.chat_ended(1).expect("the chat said why");
        assert!(why.contains("timed out"), "{why}");
        out.send(Out::Bytes(b"still here".to_vec(), Default::default())).unwrap();
        let early = until(going.as_mut(), Duration::from_secs(5), || told.data() == b"still here").await;
        assert!(early.is_none(), "{early:?}");
        out.send(Out::Close).unwrap();
        assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client");
    }

    #[tokio::test]
    async fn a_host_that_drops_each_new_session_is_not_signed_in_to_again_and_again() {
        let _one = one_at_a_time();
        let server = MuxServer::new(true);
        let host = Host::new().await;
        *host.creds.lock().unwrap() = Some(server.creds(server.at.port()));
        let told = Told::default();
        let (out, out_rx) = unbounded_channel();
        let deliver = |net| told.tell(net);
        let going = run(host.params(), out_rx, &deliver);
        tokio::pin!(going);
        let early = until(going.as_mut(), Duration::from_secs(10), || told.icons().is_some()).await;
        assert!(early.is_none(), "{early:?}");

        // Lost soon after it came up: signed in to again at once, once.
        host.drop_after_login.store(true, Ordering::SeqCst);
        host.cut();
        let early = until(going.as_mut(), SIDE_CHECK + Duration::from_secs(5), || {
            host.logins.load(Ordering::SeqCst) == 2
        })
        .await;
        assert!(early.is_none(), "{early:?}");
        // That one goes as soon too: no more until something asks.
        assert!(runs_for(going.as_mut(), SIDE_CHECK * 3).await.is_none());
        assert_eq!(host.logins.load(Ordering::SeqCst), 2);
        out.send(Out::ChatOpen { pane: 1, generation: 1 }).unwrap();
        let early = until(going.as_mut(), Duration::from_secs(10), || host.logins.load(Ordering::SeqCst) == 3).await;
        assert!(early.is_none(), "{early:?}");
        out.send(Out::Close).unwrap();
        assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client");
    }

    #[tokio::test]
    async fn an_upload_given_up_while_the_session_beside_quic_comes_ends_at_once() {
        let _one = one_at_a_time();
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let server = MuxServer::new(true);
        let carried = carried(&server, server.at, port).await;
        let told = Told::default();
        let deliver = |net| told.tell(net);
        let params = params(port, None);
        let (out, out_rx) = unbounded_channel();
        // A sign-in that takes its time.
        let side = SideStart::Signing(Box::pin(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Err::<SignedIn, _>(anyhow!("never"))
        }));
        let going = carry(
            &params,
            &deliver,
            out_rx,
            Carrier::Quic(carried),
            side,
            None,
            Some(the_cli()),
        );
        tokio::pin!(going);
        out.send(Out::Upload { draft: false, id: 7, name: "notes.txt".into(), path: "/nonexistent/notes.txt".into() }).unwrap();
        assert!(runs_for(going.as_mut(), Duration::from_millis(300)).await.is_none());
        assert_eq!(told.uploaded(7), None, "waiting for the session");
        out.send(Out::CancelUpload(7)).unwrap();
        let early = until(going.as_mut(), Duration::from_secs(2), || told.uploaded(7).is_some()).await;
        assert!(early.is_none(), "{early:?}");
        assert_eq!(told.uploaded(7), Some(Err("cancelled".into())));
        out.send(Out::Close).unwrap();
        assert_eq!(ended(going.as_mut(), Duration::from_secs(5)).await.unwrap(), "closed by the client");
    }
}
