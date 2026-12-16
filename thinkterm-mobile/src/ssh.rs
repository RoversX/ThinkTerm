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

use crate::{addresses, icons};
use crate::monitor::{SampleKind, MAX_PROCESS_ROWS};
use anyhow::{anyhow, Context, Result};
use russh::client::{self, Handler};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::ChannelMsg;
use futures::FutureExt;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use thinkterm_tab_icons::WireCatalog;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

#[derive(Debug, Clone)]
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

#[derive(Debug, Clone)]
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
}

/// A host the connection goes through on its way, as `ssh -J` has it: it
/// is signed in to with its own login, its key held to its own pin, and
/// the session to the host runs end to end through a channel on it. It
/// passes the host's bytes along, encrypted, and sees none of them.
#[derive(Debug, Clone)]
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

pub enum Out {
    Bytes(Vec<u8>),
    /// A file of this device's to leave on the host, beside the protocol
    /// (`upload`): read as it is sent, never held whole.
    Upload {
        id: u64,
        name: String,
        path: String,
    },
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
    /// Run `command` on a channel of its own for the server status page,
    /// as `generation`, and again each time it ends by itself
    /// (`monitor`).
    MonitorOpen { generation: u64, kind: SampleKind, command: String },
    /// Close the server status channel `generation`.
    MonitorClose(u64),
    Close,
}

#[derive(Debug)]
pub enum Net {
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
    /// as a person writes it.
    Connected {
        via: Option<String>,
    },
    Data(Vec<u8>),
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
    },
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
                "the host's key changed: expected {known}, got {fingerprint}. If the host was reinstalled, forget it and add it again"
            )),
            Some(_) => Ok(true),
            None => Err(anyhow!("host key approval required before authentication")),
        }
    }
}

/// Asked of the user's login shell: where the host keeps its ThinkTerm.
/// An exec session runs with the daemon's bare PATH (on macOS without
/// /usr/local/bin, where the desktop's CLI lives); the login shell's
/// profile sets the user's own. The usual places come after, for a
/// profile that sets nothing. Prints the path, or exits 127.
const PROBE: &str = "for b in thinkterm wezterm; do \
    p=$(command -v \"$b\" 2>/dev/null) && { printf %s\\\\n \"$p\"; exit 0; }; done; \
    for p in \"$HOME/.local/bin/thinkterm\" /usr/local/bin/thinkterm /opt/homebrew/bin/thinkterm \
    /Applications/ThinkTerm.app/Contents/MacOS/thinkterm; do \
    [ -x \"$p\" ] && { printf %s\\\\n \"$p\"; exit 0; }; done; exit 127";

/// A word for the remote shell, whatever is in it.
pub(crate) fn shell_quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', "'\\''"))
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
    reader: russh::ChannelReadHalf,
    writer: russh::ChannelWriteHalf<client::Msg>,
    /// What came of a line not yet ended.
    partial: Vec<u8>,
    /// The end of what the command said on stderr, and how it ended.
    err: String,
    exit: Option<u32>,
}

/// Longest line taken from the bridge; a longer one is dropped whole.
const CHAT_LINE: usize = thinkterm_agent_chat::CHAT_LINE_BYTES;
/// Of the bridge's stderr this much of the end is kept: enough for clap's
/// "unrecognized subcommand" over the usage and help lines it prints after.
const CHAT_ERR_KEPT: usize = 4 << 10;

impl Chat {
    async fn open(session: &client::Handle<HostKeyCheck>, command: String, generation: u64) -> Result<Self> {
        let channel = bounded("opening the chat's channel", session.channel_open_session()).await?;
        bounded("starting the chat", channel.exec(true, command)).await?;
        let (reader, writer) = channel.split();
        Ok(Self {
            generation,
            reader,
            writer,
            partial: Vec::new(),
            err: String::new(),
            exit: None,
        })
    }

    async fn send(&mut self, line: &str) -> Result<()> {
        let mut bytes = line.as_bytes().to_vec();
        bytes.push(b'\n');
        self.writer.data(&bytes[..]).await.context("writing to the chat")?;
        #[cfg(target_os = "ios")]
        crate::performance::record(&crate::performance::CHAT_TX, bytes.len() as u64);
        Ok(())
    }

    async fn close(self) {
        let _ = self.writer.eof().await;
        let _ = self.writer.close().await;
    }

    /// Takes in what the channel said: its lines go on as they end; its
    /// end comes back, to be said once the chat is let go.
    fn take(&mut self, msg: Option<ChannelMsg>, deliver: &dyn Fn(Net)) -> Option<Net> {
        match msg {
            Some(ChannelMsg::Data { data }) => {
                #[cfg(target_os = "ios")]
                crate::performance::record(&crate::performance::CHAT_RX, data.len() as u64);
                self.partial.extend_from_slice(&data);
                while let Some(at) = self.partial.iter().position(|&b| b == b'\n') {
                    let line: Vec<u8> = self.partial.drain(..=at).collect();
                    let line = String::from_utf8_lossy(&line[..line.len() - 1]).trim_end().to_string();
                    if !line.is_empty() {
                        deliver(Net::ChatLine {
                            generation: self.generation,
                            line,
                        });
                    }
                }
                if self.partial.len() > CHAT_LINE {
                    self.partial.clear();
                }
                None
            }
            Some(ChannelMsg::ExtendedData { data, .. }) => {
                self.err.push_str(&String::from_utf8_lossy(&data));
                if self.err.len() > CHAT_ERR_KEPT {
                    let mut cut = self.err.len() - CHAT_ERR_KEPT;
                    while !self.err.is_char_boundary(cut) {
                        cut += 1;
                    }
                    self.err.drain(..cut);
                }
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
/// 2), and the line of stderr that says what went wrong: clap's `error:`
/// line, else the last there is.
fn chat_ended(exit: Option<u32>, err: &str) -> (bool, Option<String>) {
    let lines: Vec<&str> = err.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let error = lines.iter().find(|l| l.starts_with("error:")).or(lines.last());
    let missing = exit == Some(2)
        && lines
            .iter()
            .any(|l| l.contains("unrecognized subcommand") || l.contains("unexpected argument"));
    (missing, error.map(|l| l.to_string()))
}

/// What runs the chat's bridge for `pane`: the CLI the protocol runs, when
/// it was found; the remote command set by hand, with the chat in place of
/// its proxy, when it is the CLI's proxy (its mux options kept, so the pane
/// is the same mux's); else whatever CLI the login shell finds.
fn chat_command(cli: Option<&str>, remote_command: &str, pane: u32) -> String {
    if let Some(cli) = cli {
        return format!("exec {} cli --prefer-mux agent chat --pane {pane}", shell_quote(cli));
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
async fn chat_wait(chats: &mut [Chat]) -> (usize, Option<ChannelMsg>) {
    if chats.is_empty() {
        return std::future::pending().await;
    }
    let waits = chats.iter_mut().map(|chat| Box::pin(chat.reader.wait()));
    let (msg, at, _) = futures::future::select_all(waits).await;
    (at, msg)
}

/// The chats' channels, run beside the protocol's and polled with it:
/// their openings, writes and closes wait here, never in the loop that
/// reads the protocol, whose reading must not stop (`run`). Several may be
/// open: the one on show, and ones left a while ago, kept to show again
/// at once.
async fn run_chat(
    session: &client::Handle<HostKeyCheck>,
    cli: Option<String>,
    remote_command: String,
    mut asks: UnboundedReceiver<ChatAsk>,
    deliver: &dyn Fn(Net),
) {
    let mut chats: Vec<Chat> = Vec::new();
    loop {
        tokio::select! {
            ask = asks.recv() => match ask {
                None => break,
                Some(ChatAsk::Open { pane, generation }) => {
                    let command = chat_command(cli.as_deref(), &remote_command, pane);
                    match Chat::open(session, command, generation).await {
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
                if let Some(ended) = chats[at].take(msg, deliver) {
                    chats.remove(at);
                    deliver(ended);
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
    Open { generation: u64, kind: SampleKind, command: String },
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
    command: String,
    reader: russh::ChannelReadHalf,
    writer: russh::ChannelWriteHalf<client::Msg>,
    frame: MonitorFrame,
    err: String,
    exit: Option<u32>,
    started: tokio::time::Instant,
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
        kind: SampleKind,
        command: String,
    ) -> Result<(Self, u32)> {
        let asked = std::time::Instant::now();
        let channel = bounded("opening the server status channel", session.channel_open_session()).await?;
        let latency = asked.elapsed().as_millis().min(u32::MAX as u128) as u32;
        bounded("starting the server status", channel.exec(true, command.clone())).await?;
        let (reader, writer) = channel.split();
        let watched = Self {
            generation,
            command,
            reader,
            writer,
            frame: MonitorFrame::new(kind),
            err: String::new(),
            exit: None,
            started: tokio::time::Instant::now(),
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
                self.err.push_str(&String::from_utf8_lossy(&data));
                if self.err.len() > MONITOR_ERR_KEPT {
                    let mut cut = self.err.len() - MONITOR_ERR_KEPT;
                    while !self.err.is_char_boundary(cut) {
                        cut += 1;
                    }
                    self.err.drain(..cut);
                }
                None
            }
            Some(ChannelMsg::ExitStatus { exit_status }) => {
                self.exit = Some(exit_status);
                None
            }
            Some(ChannelMsg::Close) | None => Some(match self.exit {
                Some(0) if self.frame.last_sample.is_some() => Ok(()),
                exit => {
                    let said = self.err.lines().map(str::trim).filter(|l| !l.is_empty()).last();
                    Err(match (exit, said) {
                        (_, Some(said)) => said.to_string(),
                        (Some(code), None) => format!("the host's script ended with status {code}"),
                        (None, None) => "the host ended the server status".to_string(),
                    })
                }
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
/// once while it is wanted; one that fails is said, and left.
async fn run_monitor(
    session: &client::Handle<HostKeyCheck>,
    mut asks: UnboundedReceiver<MonitorAsk>,
    deliver: &dyn Fn(Net),
) {
    let mut watched: Vec<Watched> = Vec::new();
    let open = |generation: u64, kind: SampleKind, command: String| async move {
        match Watched::open(session, generation, kind, command).await {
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
                Some(MonitorAsk::Open { generation, kind, command }) => {
                    if let Some(at) = watched.iter().position(|w| w.generation == generation) {
                        watched.remove(at).close().await;
                    }
                    if let Some(opened) = open(generation, kind, command).await {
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
                    match ended {
                        Ok(()) if done.started.elapsed() >= MONITOR_RUN_MIN => {
                            if let Some(opened) = open(done.generation, done.frame.kind, done.command).await {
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
                    quiet.close().await;
                    deliver(Net::MonitorEnded { generation, reason: "the host did not finish a monitor sample in time".into() });
                }
            }
        }
    }
    for w in watched {
        w.close().await;
    }
}

/// The CLI's path on the host, from the probe. Only the probe runs in
/// the login shell: a profile may print, and on the channel that
/// carries the protocol that would be corruption. The last line that
/// looks like a path is the answer, whatever came before it.
async fn find_cli(session: &client::Handle<HostKeyCheck>) -> Result<String> {
    let mut probe = bounded("opening the probe channel", session.channel_open_session()).await?;
    let command = format!("exec \"${{SHELL:-/bin/sh}}\" -lc '{PROBE}'");
    bounded("probing for thinkterm", probe.exec(true, command)).await?;
    let (mut out, mut err, mut status) = (Vec::new(), String::new(), None);
    loop {
        match tokio::time::timeout(STEP, probe.wait()).await {
            Ok(Some(ChannelMsg::Data { data })) => out.extend_from_slice(&data),
            Ok(Some(ChannelMsg::ExtendedData { data, .. })) => {
                err.push_str(&String::from_utf8_lossy(&data));
            }
            Ok(Some(ChannelMsg::ExitStatus { exit_status })) => status = Some(exit_status),
            Ok(Some(ChannelMsg::Close)) | Ok(None) => break,
            Ok(Some(_)) => {}
            Err(_) => anyhow::bail!("probing for thinkterm timed out"),
        }
    }
    let text = String::from_utf8_lossy(&out);
    let found = text
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| l.starts_with('/') && (l.ends_with("/thinkterm") || l.ends_with("/wezterm")));
    match found {
        Some(path) => Ok(path.to_string()),
        None => {
            let err = err.trim();
            let detail = if err.is_empty() {
                match status {
                    Some(127) | None => String::new(),
                    Some(code) => format!(" (the shell exited with {code})"),
                }
            } else {
                format!(": {}", err.lines().last().unwrap_or(""))
            };
            anyhow::bail!(
                "no thinkterm on the host{detail}. Install it there, or set the host's remote command"
            )
        }
    }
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

/// Where the desktop leaves what is dropped on a remote terminal, under
/// the login's home (`native_settings::DEFAULT_REMOTE_DROP_DESTINATION`).
const UPLOADS: &str = "ThinkTerm_Uploads";

/// The line the upload's answer is on: whatever a profile says comes
/// before it.
const UPLOADED: &str = "thinkterm-upload ";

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

/// Leaves what it reads in the uploads folder under `$1` -- or under
/// that name with ` (1)`, ` (2)`... before its extension where one is
/// there already, the desktop's collision names -- and prints where. It
/// is written beside its place first and moved there only once all `$2`
/// bytes of it have come: an upload given up, or cut off with its
/// connection, leaves nothing behind. The name is claimed by creating it
/// (`set -C`, which fails on one that is there), so two uploads of one
/// name ending together never both take it. `/bin/sh` runs it, whatever
/// the login shell is.
fn upload_command(name: &str, size: u64) -> String {
    format!(
        r#"/bin/sh -c 'd="$HOME/{UPLOADS}"; mkdir -p "$d" || exit 1; n=$1; t="$d/.thinkterm-upload.$$"; cat > "$t" || {{ rm -f "$t"; exit 1; }}; if [ "$(wc -c < "$t" | tr -d " ")" != "$2" ]; then rm -f "$t"; exit 1; fi; b=${{n%.*}}; e=${{n##*.}}; if [ "$b" = "$n" ]; then e=; else e=.$e; fi; p="$d/$n"; i=1; while :; do if [ ! -e "$p" ] && [ ! -L "$p" ]; then (set -C; : > "$p") 2>/dev/null && break; [ -e "$p" ] || [ -L "$p" ] || {{ rm -f "$t"; exit 1; }}; fi; p="$d/$b ($i)$e"; i=$((i+1)); done; mv -f "$t" "$p" || {{ rm -f "$t" "$p"; exit 1; }}; printf "\n{UPLOADED}%s\n" "$p"' sh {} {size}"#,
        shell_quote(name)
    )
}

/// Where the upload's answer says the file is.
fn uploaded_path(out: &[u8]) -> Option<String> {
    String::from_utf8_lossy(out)
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(UPLOADED))
        .filter(|path| path.starts_with('/'))
        .map(str::to_string)
}

/// How much of a file goes in one message: small enough that an upload
/// given up stops soon and its progress moves smoothly.
const UPLOAD_CHUNK: usize = 32 * 1024;

/// The most of the host's own words an upload keeps: its answer is the
/// last line, and whatever a login profile prints comes before it.
const UPLOAD_SAID: usize = 64 * 1024;

/// How long a connection has to show it still carries anything when asked
/// (`Out::Probe`): long enough for a slow line, short of what a person
/// waits before they kill the app.
const PROBE_WAIT: Duration = Duration::from_secs(5);

/// A probe's channel is asked for behind whatever the session has queued,
/// and uploads queue a lot: on a slow line its answer comes long after
/// `PROBE_WAIT`. While an upload is under way and the host took more of
/// one in this recently -- counted from the probe's asking, so a phone that
/// slept with the connection dead is not fooled by what moved before --
/// the probe waits on. A host says it took more by widening the upload's
/// window, half the window at a time (a megabyte, for OpenSSH): long
/// enough for the first such step of three uploads started together on a
/// line of a megabit a second, and no longer, for a connection that died.
const UPLOAD_STILL: Duration = Duration::from_secs(30);

/// How many uploads go at once; the rest wait their turn. Each is a
/// channel of the session's, and a host allows only so many (OpenSSH's
/// `MaxSessions` is 10, the terminal's own among them).
const UPLOADS_AT_ONCE: usize = 3;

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
/// is, and a file that had already landed is removed again.
async fn upload(
    session: &client::Handle<HostKeyCheck>,
    name: &str,
    path: &str,
    cancel: &tokio::sync::watch::Receiver<bool>,
    progress: &dyn Fn(u64, u64),
    took: &dyn Fn(),
) -> Result<String> {
    use std::io::Read as _;
    let cancelled = || *cancel.borrow();
    let mut file = std::fs::File::open(path).context("opening the file")?;
    let total = file.metadata().context("reading the file's size")?.len();
    let channel = bounded("opening a channel", session.channel_open_session()).await?;
    let command = upload_command(&upload_name(name), total);
    let send = async {
        bounded("exec", channel.exec(true, command)).await?;
        // As the protocol's channel: the writer waits for the remote's
        // window, which grows only as the reader takes messages in.
        let (mut reader, writer) = channel.split();
        let write = async {
            let mut chunk = vec![0u8; UPLOAD_CHUNK];
            let mut sent = 0u64;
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
                #[cfg(target_os = "ios")]
                crate::performance::record(&crate::performance::UPLOAD_TX, read as u64);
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
                    Some(ChannelMsg::ExtendedData { data, .. }) => err = String::from_utf8_lossy(&data).to_string(),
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
                _ => {
                    let said = err.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("").trim();
                    match said.is_empty() {
                        true => Err(anyhow!("the host did not take the file")),
                        false => Err(anyhow!("{said}")),
                    }
                }
            }
        };
        let (written, read) = tokio::join!(write, read);
        if cancelled() {
            let _ = writer.close().await;
            // Given up after the last of it went: the host may have put
            // the file in its place already, and it is taken away again.
            if let Ok(landed) = &read {
                let _ = output(session, format!("rm -f -- {}", shell_quote(landed)), UPLOAD_SAID).await;
            }
            anyhow::bail!("cancelled");
        }
        // Why the sending stopped is the reason, before what the host
        // made of a file that came short.
        match (written, read) {
            (Err(err), _) => Err(err),
            (Ok(()), read) => read,
        }
    };
    match tokio::time::timeout(UPLOAD_DEADLINE, send).await {
        Ok(sent) => sent,
        Err(_) => Err(anyhow!("no end in {} s", UPLOAD_DEADLINE.as_secs())),
    }
}

/// The host desktop's tab icon cards, as its server gives a page them
/// (`icons`): its settings, then the glyphs it imported that they name.
async fn tab_icons(session: &client::Handle<HostKeyCheck>) -> Result<WireCatalog> {
    // Room for what a login profile prints before the file.
    let out = output(session, icons::settings_command(), icons::SETTINGS_LIMIT + 64 * 1024).await?;
    let cards = icons::desktop_cards(&out).ok_or_else(|| anyhow!("no answer from /bin/sh on the host"))?;
    let hashes = icons::imported(&cards);
    // Glyphs that cannot be read are left out and the cards kept, as the
    // host's server sends them to a page.
    let svgs = match hashes.is_empty() {
        true => Default::default(),
        false => output(session, icons::svgs_command(&hashes), icons::svgs_limit(hashes.len()))
            .await
            .map(|out| icons::imported_svgs(&out, &hashes))
            .unwrap_or_default(),
    };
    Ok(cards.wire(|hash| svgs.get(hash).cloned()))
}

/// Start the connection on its own thread. Returns the sender for bytes
/// to write; dropping it (or sending `Out::Close`) ends the session.
pub fn spawn(params: SshParams, deliver: Box<dyn Fn(Net) + Send>) -> UnboundedSender<Out> {
    let (out_tx, out_rx) = unbounded_channel();
    std::thread::Builder::new()
        .name("thinkterm-net".into())
        .spawn(move || {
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
        Err(_) => Err(anyhow!("{what} timed out")),
    }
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
                bounded("password auth", session.authenticate_password(user, password.as_str())).await?
            }
        })
    }
    .await
    .with_context(|| format!("signing in to {who}"))?;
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
                log::warn!("turning off Nagle's algorithm for {host}:{port}: {err}");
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

/// The jump host's key is not pinned yet: the person is asked about it
/// (`HostKeyRequired` with `jump`) only once no other way to the host got
/// through -- a later address may reach it over the tailnet instead, with
/// no jump host -- and nothing goes to the jump host meanwhile.
#[derive(Debug)]
struct JumpKeyAsked {
    fingerprint: String,
    /// The jump host's other address that showed it, if not its own.
    address: Option<String>,
}

impl std::fmt::Display for JumpKeyAsked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the jump host's ssh transport: host key approval required before authentication")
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
            Some(Ok(stream)) => Ok((Box::new(stream) as Stream, Duration::ZERO, ())),
            Some(Err(err)) => Err(err.context("reaching the jump host through the tailnet")),
            None => {
                let began = std::time::Instant::now();
                let stream = tcp(&host, port).await?;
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
    if dial.is_err() && jump.known_host.is_none() {
        if let Some(fingerprint) = seen.lock().unwrap().clone() {
            return Err(JumpKeyAsked {
                fingerprint,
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

/// A session signed in to the host, and what it took to reach it.
struct SignedIn {
    session: client::Handle<HostKeyCheck>,
    /// The jump host's session it runs through, held as long as it.
    _through: Option<Arc<client::Handle<HostKeyCheck>>>,
    /// The other address of the host's it went through, as a person
    /// writes it (`addresses`).
    via: Option<String>,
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
                Some(Ok(stream)) => return Ok((Box::new(stream) as Stream, Duration::ZERO, false)),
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
                    Ok((Box::new(tunnel.into_stream()) as Stream, Duration::ZERO, true))
                }
                None => {
                    let began = std::time::Instant::now();
                    let stream = tcp(&host, port).await?;
                    Ok((Box::new(stream) as Stream, began.elapsed(), false))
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
    let (dial, address, through_jump) =
        match transport(&config, &own, candidates, one_at_a_time, &params.known_host, &seen, reach).await {
            Ok(reached) => reached,
            Err(err) => {
                // A jump host that would not have this one says why, rather
                // than each address the same; one whose key is to approve
                // asks for that now, no other way having got through.
                if let Some(Some(Err(failed))) = jump_login.as_ref().map(|login| login.peek()) {
                    if let Some(asked) = failed.downcast_ref::<JumpKeyAsked>() {
                        deliver(Net::HostKeyRequired {
                            request_id: params.request_id.clone(),
                            fingerprint: asked.fingerprint.clone(),
                            jump: true,
                            address: asked.address.clone(),
                        });
                    }
                    return Err(anyhow!("{failed:#}"));
                }
                if several {
                    addresses::forget_reached(&own.0, own.1, &way);
                }
                return Err(err);
            }
        };
    let _through = match (through_jump, jump_login.as_ref().and_then(|login| login.peek())) {
        (true, Some(Ok(session))) => Some(Arc::clone(session)),
        _ => None,
    };
    drop(jump_login);
    if dial.is_err() && params.known_host.is_none() {
        if let Some(fingerprint) = seen.lock().unwrap().clone() {
            deliver(Net::HostKeyRequired {
                request_id: params.request_id.clone(),
                fingerprint,
                jump: false,
                address: (address != own).then(|| addresses::shown(&address, params.port)),
            });
        }
    }
    let mut session = dial.context("ssh transport")?;
    sign_in(&mut session, &params.user, &params.auth, "the host", (&params.host, params.port)).await?;
    if several {
        addresses::remember_reached(&own.0, own.1, &way, &address);
    }
    let via = (address != own).then(|| addresses::shown(&address, params.port));
    Ok(SignedIn { session, _through, via })
}

async fn run(
    params: SshParams,
    mut out_rx: UnboundedReceiver<Out>,
    deliver: &dyn Fn(Net),
) -> Result<String> {
    let SignedIn { session, _through, via } = signed_in(&params, deliver).await?;

    let mut channel = bounded("opening a session channel", session.channel_open_session()).await?;
    // The CLI's path, when found, runs the chat's bridge too.
    let mut cli = None;
    let command = if params.remote_command.trim().is_empty() {
        let found = find_cli(&session).await?;
        let command = format!("exec {} cli --prefer-mux proxy", shell_quote(&found));
        cli = Some(found);
        command
    } else {
        params.remote_command.clone()
    };
    let command = command.as_str();
    bounded("exec", channel.exec(true, command)).await?;
    deliver(Net::Connected { via });

    // A write waits for the remote's window, and the window only grows
    // through messages the reader takes in; russh parks its session loop
    // on a full inbound queue. So the writer runs apart from the reader,
    // and a stalled write never stops the reading.
    let (mut reader, writer) = channel.split();
    // Files go on channels of their own, opened here where the session is.
    let (upload_tx, mut upload_rx) = unbounded_channel::<Out>();
    let mut sender = tokio::spawn(async move {
        while let Some(out) = out_rx.recv().await {
            match out {
                Out::Bytes(bytes) => {
                    writer.data(&bytes[..]).await.context("writing to the channel")?;
                    #[cfg(target_os = "ios")]
                    crate::performance::record(&crate::performance::MUX_TX, bytes.len() as u64);
                }
                beside @ (Out::Upload { .. }
                | Out::CancelUpload(_)
                | Out::Probe
                | Out::ChatOpen { .. }
                | Out::ChatLine { .. }
                | Out::ChatClose(_)
                | Out::MonitorOpen { .. }
                | Out::MonitorClose(_)) => {
                    let _ = upload_tx.send(beside);
                }
                Out::Close => break,
            }
        }
        let _ = writer.eof().await;
        let _ = writer.close().await;
        Ok::<(), anyhow::Error>(())
    });
    // What the command last said and how it ended: the reason a session
    // that dies at once gives, instead of a bare "ended".
    let (mut last_err, mut exit) = (String::new(), None);
    // The host's tab icons come on channels of their own while the
    // terminal is already in use.
    let cards = tab_icons(&session);
    tokio::pin!(cards);
    let mut cards_read = false;
    // How many uploads are under way, and when the host last took more of
    // one in: a probe stuck behind their data is no sign of a dead
    // connection while they go on moving (`UPLOAD_STILL`).
    let going = std::cell::Cell::new(0usize);
    let moved = std::cell::Cell::new(None::<std::time::Instant>);
    // Uploads under way, each on its channel while the terminal goes on,
    // and those waiting their turn.
    let mut uploads = futures::stream::FuturesUnordered::new();
    let mut waiting: std::collections::VecDeque<(u64, String, String)> = Default::default();
    // Each one's word that it was given up, until it ends.
    let mut cancels: std::collections::HashMap<u64, tokio::sync::watch::Sender<bool>> = Default::default();
    // A look at whether the connection still carries anything: a channel
    // opened and closed again, which needs the host's answer.
    let mut probes = futures::stream::FuturesUnordered::new();
    // The chat's channel, in a future of its own polled with the protocol.
    let (chat_tx, chat_rx) = unbounded_channel::<ChatAsk>();
    let chats = run_chat(&session, cli.clone(), params.remote_command.clone(), chat_rx, deliver);
    tokio::pin!(chats);
    let mut chats_done = false;
    // The server status page's channels, likewise.
    let (monitor_tx, monitor_rx) = unbounded_channel::<MonitorAsk>();
    let monitors = run_monitor(&session, monitor_rx, deliver);
    tokio::pin!(monitors);
    let mut monitors_done = false;
    let start = |id: u64, name: String, path: String, cancels: &mut std::collections::HashMap<u64, tokio::sync::watch::Sender<bool>>| {
        let (cancel_tx, cancel) = tokio::sync::watch::channel(false);
        cancels.insert(id, cancel_tx);
        let (session, moved) = (&session, &moved);
        async move {
            // Told at each hundredth, not at each message.
            let last = std::cell::Cell::new(u64::MAX);
            let progress = |sent: u64, total: u64| {
                let step = if total == 0 { 100 } else { sent * 100 / total };
                if last.replace(step) != step {
                    deliver(Net::UploadProgress { id, sent, total });
                }
            };
            let took = || moved.set(Some(std::time::Instant::now()));
            let result = upload(session, &name, &path, &cancel, &progress, &took).await;
            (id, result.map_err(|err| format!("{err:#}")))
        }
    };
    loop {
        tokio::select! {
            read = &mut cards, if !cards_read => {
                cards_read = true;
                deliver(Net::TabIcons(read.map_err(|err| format!("{err:#}"))));
            }
            Some(asked) = upload_rx.recv() => match asked {
                Out::Upload { id, name, path } => {
                    if uploads.len() < UPLOADS_AT_ONCE {
                        uploads.push(start(id, name, path, &mut cancels));
                        going.set(uploads.len());
                    } else {
                        waiting.push_back((id, name, path));
                    }
                }
                Out::Probe => {
                    if probes.is_empty() {
                        let (session, going, moved) = (&session, &going, &moved);
                        probes.push(async move {
                            let asked = std::time::Instant::now();
                            let open = session.channel_open_session();
                            tokio::pin!(open);
                            loop {
                                match tokio::time::timeout(PROBE_WAIT, &mut open).await {
                                    Ok(Ok(channel)) => {
                                        let _ = channel.close().await;
                                        return true;
                                    }
                                    // Turned down -- the host allows only so
                                    // many channels -- but answered: the
                                    // connection carries.
                                    Ok(Err(russh::Error::ChannelOpenFailure(_))) => return true,
                                    Ok(Err(_)) => return false,
                                    // No answer yet: behind uploads that go
                                    // on moving, it is waited for.
                                    Err(_) => {
                                        let since = moved.get().map_or(asked, |at| at.max(asked));
                                        if going.get() == 0 || since.elapsed() >= UPLOAD_STILL {
                                            return false;
                                        }
                                    }
                                }
                            }
                        });
                    }
                }
                Out::CancelUpload(id) => {
                    if let Some(at) = waiting.iter().position(|(waiting, ..)| *waiting == id) {
                        waiting.remove(at);
                        deliver(Net::Uploaded { id, result: Err("cancelled".into()) });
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
                Out::MonitorOpen { generation, kind, command } => {
                    let _ = monitor_tx.send(MonitorAsk::Open { generation, kind, command });
                }
                Out::MonitorClose(generation) => {
                    let _ = monitor_tx.send(MonitorAsk::Close(generation));
                }
                _ => {}
            },
            () = &mut chats, if !chats_done => chats_done = true,
            () = &mut monitors, if !monitors_done => monitors_done = true,
            Some(alive) = futures::StreamExt::next(&mut probes), if !probes.is_empty() => {
                if !alive {
                    // Gone without a word, as a connection is that a
                    // network change or a long sleep cut off.
                    sender.abort();
                    return Ok("the connection dropped".into());
                }
            }
            Some((id, result)) = futures::StreamExt::next(&mut uploads), if !uploads.is_empty() => {
                cancels.remove(&id);
                deliver(Net::Uploaded { id, result });
                if let Some((id, name, path)) = waiting.pop_front() {
                    uploads.push(start(id, name, path, &mut cancels));
                }
                going.set(uploads.len());
            }
            sent = &mut sender => {
                let _ = session
                    .disconnect(russh::Disconnect::ByApplication, "closed", "")
                    .await;
                return match sent {
                    Ok(Ok(())) => Ok("closed by the client".into()),
                    Ok(Err(err)) => Err(err),
                    Err(err) => Err(anyhow!("the writer ended: {err}")),
                };
            }
            msg = reader.wait() => match msg {
                Some(ChannelMsg::Data { data }) => {
                    #[cfg(target_os = "ios")]
                    crate::performance::record(&crate::performance::MUX_RX, data.len() as u64);
                    deliver(Net::Data(data.to_vec()));
                }
                Some(ChannelMsg::ExtendedData { data, .. }) => {
                    let text = String::from_utf8_lossy(&data).to_string();
                    if let Some(line) = text.lines().rev().find(|l| !l.trim().is_empty()) {
                        last_err = line.trim().to_string();
                    }
                    deliver(Net::Stderr(text))
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => {
                    exit = Some(exit_status);
                    deliver(Net::Exit(exit_status))
                }
                Some(ChannelMsg::Eof) => {}
                // The session itself ended under the channel, with no
                // word from the host: the connection was cut.
                None if exit.is_none() => {
                    sender.abort();
                    return Ok("the connection dropped".into());
                }
                Some(ChannelMsg::Close) | None => {
                    sender.abort();
                    let mut reason = String::from("the remote command ended");
                    if let Some(code) = exit.filter(|c| *c != 0) {
                        reason.push_str(&format!(" with status {code}"));
                    }
                    if !last_err.is_empty() {
                        reason.push_str(&format!(": {last_err}"));
                    }
                    return Ok(reason);
                }
                Some(_) => {}
            },
        }
    }
}

#[cfg(test)]
mod chat_tests {
    use super::*;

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
    }

    #[test]
    fn the_chat_runs_where_the_proxy_does() {
        assert_eq!(
            chat_command(Some("/opt/tt/thinkterm"), "", 3),
            "exec '/opt/tt/thinkterm' cli --prefer-mux agent chat --pane 3"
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

    struct PasswordServer(Arc<AtomicUsize>);
    impl russh::server::Handler for PasswordServer {
        type Error = anyhow::Error;
        async fn auth_password(&mut self, _: &str, password: &str) -> Result<russh::server::Auth> {
            assert_eq!(password, "test-secret");
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(russh::server::Auth::Accept)
        }
    }

    /// A server with a key of its own, on a port of its own, that takes
    /// one connection: its key's fingerprint, its port, and how many
    /// logins it took.
    async fn one_server() -> (String, u16, Arc<AtomicUsize>) {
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
        assert!(!events.borrow().iter().any(|event| matches!(event, Net::HostKeyRequired { .. })));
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
        };
        let err = format!("{:#}", run(params, receiver, &|_| {}).await.unwrap_err());
        assert!(err.starts_with("none of the host's addresses answered: "), "{err}");
        // The host's own is written without its port, as the host is.
        assert!(err.contains("answered: 127.0.0.1: ") && err.contains(&format!("; 127.0.0.1:{other}: ")), "{err}");
    }

    #[tokio::test]
    async fn unknown_and_changed_keys_never_receive_credentials() {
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
        // The same real SSH transport is exercised with no pin, a mismatched
        // pin and the explicitly approved pin. No UI or transport mock.
        for (known_host, expected_auth, expected_challenge) in [
            (None, 0, true),
            (Some("SHA256:wrong".to_string()), 0, false),
            (Some(fingerprint.clone()), 1, false),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let count = Arc::new(AtomicUsize::new(0));
            let server_count = count.clone();
            let server_config = config.clone();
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
            let params = SshParams {
                request_id: "attempt-42".into(),
                host: "127.0.0.1".into(),
                port,
                user: "test".into(),
                auth: Auth::Password("test-secret".into()),
                known_host,
                remote_command: "test".into(),
                keepalive_secs: 0,
                jump: None,
                other_addresses: Vec::new(),
            };
            // The server intentionally refuses opening a session after auth.
            let result = tokio::time::timeout(
                Duration::from_secs(3),
                run(params, receiver, &|event| events.borrow_mut().push(event)),
            )
            .await;
            assert!(result
                .expect("transport completes within the test deadline")
                .is_err());
            assert_eq!(count.load(Ordering::SeqCst), expected_auth);
            let challenges: Vec<_> = events
                .borrow()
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

    fn new_key() -> (russh::keys::PrivateKey, String) {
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
    async fn serve<H: russh::server::Handler + Send + 'static>(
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
        assert_eq!(jump_logins.load(Ordering::SeqCst), logins);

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
        let command = upload_command("it's (1).png", 42);
        assert!(command.starts_with("/bin/sh -c '") && command.ends_with(r"sh 'it'\''s (1).png' 42"), "{command}");
    }

    #[test]
    fn the_host_says_where_an_upload_landed() {
        assert_eq!(
            uploaded_path(b"Welcome!\n\nthinkterm-upload /home/user/ThinkTerm_Uploads/a (1).png\n"),
            Some("/home/user/ThinkTerm_Uploads/a (1).png".to_string())
        );
        assert_eq!(uploaded_path(b"sh: cat: write error\n"), None);
        assert_eq!(uploaded_path(b"thinkterm-upload relative\n"), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_upload_command_keeps_both_of_two_files_with_one_name() {
        use std::io::Write as _;
        let home = tempfile::tempdir().unwrap();
        let send = |name: &str, bytes: &[u8], size: u64| {
            let mut child = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(upload_command(name, size))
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
            let command = upload_command("same.txt", 2).replacen("/bin/sh -c", &format!("{shell} -c"), 1);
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

    fn sshd_binary() -> Option<&'static str> {
        ["/usr/sbin/sshd", "/usr/bin/sshd"]
            .into_iter()
            .find(|path| std::path::Path::new(path).exists())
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

    fn sshd_binary() -> Option<&'static str> {
        ["/usr/sbin/sshd", "/usr/bin/sshd"]
            .into_iter()
            .find(|path| std::path::Path::new(path).exists())
    }

    /// A signed-in session to a test sshd of this user's, and the sshd.
    async fn reached(dir: &std::path::Path) -> Option<(Remote, TestSshd)> {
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
                 AuthenticationMethods publickey\nUsePAM no\nStrictModes no\nPrintMotd no\n",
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
        };
        let signed = signed_in(&params, &|_: Net| {}).await.expect("signed in");
        Some((Remote(signed), server))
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
