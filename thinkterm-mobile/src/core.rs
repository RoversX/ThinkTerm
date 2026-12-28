//! The core thread: owns the wgpu device, the surface the shell lends it,
//! the link to the server and the App -- the same App the browser runs,
//! over the phone's [`MobilePlatform`] and [`SshLink`].
//!
//! The shape is the one the plan fixes: device and pipeline outlive any
//! surface; the surface is optional and carries a generation; drawing is a
//! request the shell fulfils from its display callback; content changes
//! only *ask* for a frame. The thread drives a `LocalPool` for the App's
//! futures and fires the App's timers itself. Nothing here waits on the
//! shell.

use crate::icons;
use crate::link::SshLink;
use crate::painter::{GlyphPainter, GlyphSeams};
use crate::platform::MobilePlatform;
use crate::ssh::files::{Ask, Page, Said};
use crate::ssh::{Net, SshParams};
use crate::{Notify, Published, ViewSet};
use anyhow::{anyhow, Context, Result};
use futures::executor::LocalPool;
use futures::task::LocalSpawnExt;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use thinkterm_font_core::FontShaper as _;
use thinkterm_font_web::{Face, FontSet, Style};
use thinkterm_agent_chat::view::{Chat as ChatModel, PendingSends, ViewChange};
use thinkterm_agent_chat::{Choice as ChatChoice, Op as ChatOp};
use thinkterm_render::pipeline::GpuTexture;
use thinkterm_web::app::{build_session, grid_for, App, PaneCell, Setup};
use thinkterm_web::attach::{answered_within, attach, Attached, ProtocolMismatch, Unanswered};
use thinkterm_web::glyphs::GlyphCache;
use thinkterm_web::gpu::Gpu;
use thinkterm_web::host::AppHost;
use crate::performance::network;
use thinkterm_web::keymap::{map_key, DomKey};
use thinkterm_web::platform::{Link, Platform, PointerInput, WheelDelta, WheelInput};
use wezterm_term::KeyModifiers;

pub type MobileApp = App<MobilePlatform, SshLink>;

/// Each core owns its surface and device. Initialize the shared backend only
/// when a renderer is needed and keep its native driver loaded across core lifetimes.
fn gpu_instance() -> &'static wgpu::Instance {
    static INSTANCE: std::sync::LazyLock<wgpu::Instance> = std::sync::LazyLock::new(|| {
        wgpu::Instance::new(&wgpu::InstanceDescriptor {
            #[cfg(target_vendor = "apple")]
            backends: wgpu::Backends::METAL,
            #[cfg(not(target_vendor = "apple"))]
            backends: wgpu::Backends::PRIMARY,
            ..Default::default()
        })
    });
    &INSTANCE
}

/// The views are made again at most this often: a burst of output is
/// one publication per frame, not one per change.
const VIEWS_EVERY: Duration = Duration::from_millis(16);
const MOBILE_ATLAS_SIDE: u32 = 1024;
const TERMINAL_LAYOUT_EVERY: Duration = Duration::from_secs(5);
const LIST_LAYOUT_EVERY: Duration = Duration::from_secs(30);
/// While a session is on show, give an idle pane two seconds to answer
/// before its last confirmation expires. Keep the longer allowance for
/// actually dropping a connection.
const CHECK_PANE_AFTER: Duration = Duration::from_secs(3);
const READY_FOR: Duration = Duration::from_secs(5);
/// A dial that failed before its connection was up is made again by
/// itself: first after this long, the wait doubling to `REDIAL_MOST`, for
/// `REDIAL_TRIES` tries (some minutes); then once the phone comes back to
/// the app or its network changes (`Cmd::CheckConnection`), or a tap.
const REDIAL_FIRST: Duration = Duration::from_secs(1);
const REDIAL_MOST: Duration = Duration::from_secs(15);
const UNOBSERVED_REDIAL_MOST: Duration = Duration::from_secs(60);
const REDIAL_TRIES: u32 = 20;

/// The shell's settings that are the core's own, for its dials -- whether
/// they may move to QUIC, and through the app's own tailnet node too
/// (`Cmd::SetSetting`): the App has no such settings.
const CORE_SETTINGS: &[&str] = &["quic", "quic_tailnet"];

/// The chat's view is made again at most this often from what its bridge
/// sends: words written as they come are a few refreshes a second, and
/// the lines of a chat opening one. Each is the whole chat, made here and
/// read again by the app, so the phone pays for every one by the length
/// of the chat: at 60 ms it was a good part of what kept a phone warm
/// while an agent wrote. The apps' line-by-line reveal smooths the steps.
const CHAT_EVERY: Duration = Duration::from_millis(150);

/// A chat's channel that ended by itself (its connection still up) is
/// opened again: first after this long, the wait doubling to the most, for
/// so many tries (a few minutes); then the chat says it was cut off, and a
/// tap opens it again.
const CHAT_REDIAL_FIRST: Duration = Duration::from_secs(1);
const CHAT_REDIAL_MOST: Duration = Duration::from_secs(15);
const CHAT_REDIAL_TRIES: u32 = 12;
/// A channel that was open this long had worked: its end starts the waits
/// over.
const CHAT_STEADY: Duration = Duration::from_secs(30);

/// Chats left are kept this long, and so many at most: one opened again
/// shows what it held at once, until its bridge has sent it anew.
const CHAT_KEPT_FOR: Duration = Duration::from_secs(30 * 60);
const CHATS_KEPT: usize = 4;

/// An agent that stops working is told as finished once it has stayed
/// stopped this long: a moment's pause between two steps is no end. The
/// desktop's thread status holds Running as long
/// (`WORK_RUNNING_FALL_DEBOUNCE`).
const AGENT_STOP_SETTLE: Duration = Duration::from_millis(800);
/// Work this short is no news when it ends: an answer at once, a command
/// run. The desktop's "done" sound keeps the same floor.
const AGENT_RUN_NEWS: Duration = Duration::from_secs(5);

/// An Agents row's state (`AgentRow::state`) that ends a run of work: it
/// went idle, finished with a result, or failed.
fn agent_ended(state: &str) -> bool {
    matches!(state, "idle" | "done" | "error")
}

/// Each agent's run of work, as last looked at: whose ended, and when its
/// end is news (`State::report_agents`).
#[derive(Default)]
struct AgentRuns {
    /// The panes whose agent works, and since when.
    working: std::collections::HashMap<u32, Instant>,
    /// The panes whose agent stopped mid-run to wait on the person, and
    /// since when that run went: it goes on once the agent works again.
    paused: std::collections::HashMap<u32, Instant>,
    /// The panes whose agent stopped working: when it stopped, and since
    /// when it had worked.
    stopped: std::collections::HashMap<u32, (Instant, Instant)>,
}

impl AgentRuns {
    /// The agents as they are now: each pane's `AgentRow::state`.
    fn note(&mut self, rows: &[(u32, &str)], now: Instant) {
        let states: std::collections::HashMap<u32, &str> = rows.iter().copied().collect();
        let mut working = std::collections::HashMap::new();
        for (&pane, &state) in &states {
            if state != "working" {
                continue;
            }
            // Back at work after a pause too short to be an end, or after
            // waiting on the person: the same run.
            let since = self
                .working
                .get(&pane)
                .copied()
                .or_else(|| self.paused.remove(&pane))
                .or_else(|| self.stopped.remove(&pane).map(|(_, since)| since))
                .unwrap_or(now);
            working.insert(pane, since);
        }
        // Idle, done or failed now: stopped. One that waits on the person
        // is told as waiting, its run kept; one gone, as nothing.
        for (pane, since) in std::mem::take(&mut self.working) {
            match states.get(&pane) {
                Some(&"working") => {}
                Some(&"blocked") => {
                    self.paused.insert(pane, since);
                }
                Some(state) if agent_ended(state) => {
                    self.stopped.insert(pane, (now, since));
                }
                _ => {}
            }
        }
        self.paused.retain(|pane, _| states.get(pane) == Some(&"blocked"));
        self.stopped.retain(|pane, _| states.get(pane).is_some_and(|state| agent_ended(state)));
        self.working = working;
    }

    /// The agents that stopped and stayed stopped (`AGENT_STOP_SETTLE`),
    /// after work long enough for its end to be news (`AGENT_RUN_NEWS`):
    /// their panes, each once.
    fn finished(&mut self, now: Instant) -> Vec<u32> {
        let mut due = Vec::new();
        self.stopped.retain(|pane, (stopped, since)| {
            if now.saturating_duration_since(*stopped) < AGENT_STOP_SETTLE {
                return true;
            }
            if stopped.saturating_duration_since(*since) >= AGENT_RUN_NEWS {
                due.push(*pane);
            }
            false
        });
        due
    }

    /// When the next stopped agent has stayed stopped long enough.
    fn next_due(&self) -> Option<Instant> {
        self.stopped.values().map(|(stopped, _)| *stopped + AGENT_STOP_SETTLE).min()
    }

    /// The agents can no longer be watched (the connection went): the
    /// runs under way are let go, so that one found stopped once they can
    /// be again is not taken as one that just ended. Those seen stop are
    /// still told.
    fn lost_sight(&mut self) {
        self.working.clear();
        self.paused.clear();
    }

    fn clear(&mut self) {
        self.working.clear();
        self.paused.clear();
        self.stopped.clear();
    }
}

/// A chat left keeps its channel open this long, so many at most: opened
/// again in that time, it is there at once, with no bridge to start anew.
/// Then the channel closes, and the host's bridge with it.
const CHANNEL_KEPT_FOR: Duration = Duration::from_secs(10 * 60);
// Leave space under the usual ten-session limit for the terminal, current
// chat, background monitor and uploads. Files borrows from the idle chats.
const CHANNELS_KEPT: usize = 10 - 3 - crate::ssh::UPLOADS_AT_ONCE;

/// An install of ThinkTerm on the host (`Core::install_start`).
struct Installing {
    sheet: crate::install::Sheet,
    /// The job's ear while it runs.
    replies: Option<tokio::sync::mpsc::UnboundedSender<crate::install::Reply>>,
    /// The sheet was closed while the job went on.
    closed: bool,
}

pub struct ConnectParams {
    pub ssh: SshParams,
    pub font_paths: Vec<String>,
    pub size_pt: f64,
    pub device_id: String,
}

pub enum Cmd {
    Attach {
        layer: usize,
        width: u32,
        height: u32,
        scale: f64,
        reply: Sender<u64>,
    },
    Resize {
        generation: u64,
        width: u32,
        height: u32,
        scale: f64,
    },
    Detach {
        generation: u64,
        reply: Sender<()>,
    },
    Render,
    SetTerminalCovered(bool),
    Animate(bool),
    Stats {
        reply: Sender<String>,
    },
    Shutdown,
    Connect {
        params: ConnectParams,
        painter: Box<dyn GlyphPainter>,
    },
    Disconnect,
    /// From the network thread; `serial` names the link it belongs to,
    /// so a retiring thread's last words never reach its successor, and
    /// `dial` the link's dial, so neither do they reach that link's next.
    Net { serial: u64, dial: u64, net: Net },
    /// The first dial finished.
    Dialed { serial: u64, outcome: Result<(), String> },
    /// The attach handshake finished.
    Attached { serial: u64, outcome: Result<Attached, String> },
    Key {
        name: String,
        ctrl: bool,
        alt: bool,
        shift: bool,
    },
    Text(String),
    Paste(String),
    Scroll(i32),
    Composing(bool),
    View {
        name: String,
        reply: Sender<String>,
    },
    /// Upload `id` is begun: its path goes into the pane focused now.
    UploadFor(u64),
    /// A file of this device's for the host's uploads folder; how it
    /// goes is kept in `Published::uploads` under `id`.
    Upload {
        id: u64,
        name: String,
        path: String,
        draft: bool,
    },
    /// `Core::upload_file_to`.
    UploadTo {
        id: u64,
        name: String,
        path: String,
        folder: String,
        connection: String,
    },
    FinishChatUpload { id: u64, discard: bool },
    CancelUpload(u64),
    /// An upload whose path goes elsewhere (a chat) than into a pane.
    UploadUnpasted(u64),
    /// `Core::check_connection`.
    CheckConnection,
    /// `Core::monitor_start`.
    MonitorStart(u32),
    /// `Core::monitor_leave`.
    MonitorLeave,
    /// `Core::monitor_stop`.
    MonitorStop,
    /// `Core::monitor_processes`.
    MonitorProcesses { on: bool, query: String },
    /// `Core::files_open`.
    FilesOpen(u32),
    /// `Core::files_list`.
    FilesList { request: u32, path: String },
    /// `Core::files_read`, `Core::files_download`, `Core::files_cancel`.
    Files(Ask),
    /// `Core::forget_host_key`.
    ForgetHostKey,
    /// `Core::forget_jump_host_key`.
    ForgetJumpHostKey,
    /// Upload `id` is done: its path goes into the pane it was started
    /// from, if that one is still on show.
    PasteUpload {
        id: u64,
        text: String,
    },
    ChromeClick {
        action: String,
        pane: Option<u32>,
        tab: Option<u32>,
    },
    SideClick {
        kind: String,
        id: Option<String>,
        flag: Option<bool>,
    },
    SideKey {
        key: String,
        value: String,
    },
    ContextMenu {
        kind: String,
        id: String,
        reply: Sender<String>,
    },
    MenuAction {
        id: String,
        reply: Sender<String>,
    },
    SetSpace(String),
    /// `Core::move_row`.
    MoveRow {
        kind: String,
        id: String,
        before: Option<String>,
    },
    TakeOver,
    /// Open or fold an agent's sub-task list in the Agents panel.
    AgentToggleSubtasks(u32),
    Pointer {
        kind: String,
        x: f64,
        y: f64,
    },
    /// A mouse's, which hovers, has buttons of its own and modifiers held.
    Mouse {
        kind: String,
        x: f64,
        y: f64,
        button: u8,
        held: bool,
        mods: KeyModifiers,
    },
    Wheel {
        x: f64,
        y: f64,
        lines: f64,
    },
    WheelPx {
        x: f64,
        y: f64,
        px: f64,
    },
    StepFont(f64),
    ScreenText {
        reply: Sender<String>,
    },
    MouseGrabbedAt {
        x: f64,
        y: f64,
        reply: Sender<bool>,
    },
    LinkAt {
        x: f64,
        y: f64,
        tap: bool,
        reply: Sender<Option<String>>,
    },
    /// Search the pane in front's scrollback; empty ends the search.
    Search {
        text: String,
        case_sensitive: bool,
    },
    SearchStep {
        older: bool,
    },
    /// Install ThinkTerm on the host last dialled, which has none, or
    /// bring the older one there to `version`, the app's (`install`).
    InstallStart {
        update: bool,
        version: String,
    },
    /// The person's answer to the install's question.
    InstallReply(crate::install::Reply),
    /// The install's sheet was closed.
    InstallClose,
    /// What install `id` says of its way.
    InstallEvent {
        id: u64,
        event: crate::install::Event,
    },
    FocusedPane {
        reply: Sender<Option<u32>>,
    },
    SetSelection {
        anchor: (usize, usize),
        head: (usize, usize),
    },
    ClearSelection,
    Preview {
        pane: usize,
        rows: usize,
    },
    ScreenPreview {
        pane: usize,
    },
    SelectedText {
        reply: Sender<Option<String>>,
    },
    SetSetting {
        key: String,
        value: String,
    },
    SetPalette(Option<String>),
    /// `Core::set_fallback_palette`.
    SetFallbackPalette {
        scheme: Option<String>,
        unchosen: Option<String>,
    },
    SetShown(bool),
    /// The shell shows one pane of a tab at a time, or the split whole.
    OnePane(bool),
    /// The shell read `Core::views` for the first time.
    ViewsRead,
    WantScreen(bool),
    /// The shell shows the views though the terminal is off screen: a list
    /// of this host's threads among other hosts'.
    ListViews(bool, Option<(u32, u32, f64)>),
    MemoryWarning,
    /// The shell groups projects by git repository: the App asks the
    /// server for them (`App::set_wants_repos`).
    WantRepos(bool),
    TextBetween {
        anchor: (usize, usize),
        head: (usize, usize),
        reply: Sender<Option<String>>,
    },
    /// The chat with the agent in a pane (`Core::chat_*`).
    Chat(ChatCmd),
    /// The conversation the shell was showing when the person acted.
    ChatAction(Option<String>, ChatCmd),
    ChatSubmit {
        request: String,
        subscription: u64,
        binding: Option<String>,
        text: String,
        attachments: Vec<thinkterm_agent_chat::Attachment>,
    },
}

/// What the shell asks of the chat on show.
pub enum ChatCmd {
    /// Show the chat with `agent` (its detection id) in `pane`, closing
    /// one shown before.
    Open { pane: u32, agent: String, subscription: Option<u64> },
    Snapshot(u64),
    Close,
    /// What to say, and the files sent with it (put on the host first).
    Send {
        text: String,
        attachments: Vec<thinkterm_agent_chat::Attachment>,
    },
    /// Talk to another model, or think harder or less.
    SetModel { model: String, effort: Option<String> },
    /// `answers`: a question's picks, one entry each (several joined by ", ").
    Answer {
        ask: String,
        choice: String,
        answers: Vec<String>,
        selections: Vec<Vec<String>>,
    },
    Interrupt,
    Older,
    Install,
    /// Have the agent take its extension in (`Op::Reload`).
    Load,
    /// Open its channel again, after it ended.
    Retry,
    /// Send again what was said as this row's id and did not go.
    Resend(String),
    /// Open or fold a row.
    Toggle(String),
    /// Show the file at `path`, as the conversation named it: its text or
    /// picture comes as "chat_file".
    OpenFile(String),
}

/// The chat on show: the pane it is with, the opening of its channel
/// whose lines count, and what its bridge said.
struct ChatSession {
    pane: u32,
    server: Option<String>,
    /// The agent as the shell named it at the opening.
    agent: String,
    generation: u64,
    /// When its channel was last opened.
    since: Instant,
    model: ChatModel,
    subscription: Option<u64>,
    revision: u64,
    touch_pending: bool,
    /// Codex quit while the chat stayed on screen. Wait for it to return
    /// before opening another channel to this pane.
    waiting_for_codex: bool,
}

/// Unresolved sends belong to a server, pane, agent and (when known)
/// conversation. A new Codex in the same pane must not inherit them.
type PendingKey = (Option<String>, u32, String, Option<String>);

/// How many named conversations of one pane keep what they left unsent:
/// going back to one of the last few finds it there, going through many
/// does not keep each one's for as long as the app runs.
const CONVERSATIONS_KEPT: usize = 4;

#[derive(Default)]
struct PendingChats {
    kept: std::collections::HashMap<PendingKey, (u64, PendingSends)>,
    /// Counts what was put in: the oldest named conversation goes first.
    put: u64,
}

impl PendingChats {
    fn insert(&mut self, key: PendingKey, sends: PendingSends) {
        self.put += 1;
        let named = key.3.is_some();
        let pane = (key.0.clone(), key.1, key.2.clone());
        self.kept.insert(key, (self.put, sends));
        if !named {
            return;
        }
        let mut of_pane: Vec<(u64, PendingKey)> = self
            .kept
            .iter()
            .filter(|((server, at, agent, binding), _)| {
                binding.is_some() && (server, at, agent) == (&pane.0, &pane.1, &pane.2)
            })
            .map(|(key, (put, _))| (*put, key.clone()))
            .collect();
        if of_pane.len() > CONVERSATIONS_KEPT {
            of_pane.sort();
            let over = of_pane.len() - CONVERSATIONS_KEPT;
            for (_, key) in of_pane.into_iter().take(over) {
                self.kept.remove(&key);
            }
        }
    }

    fn remove(&mut self, key: &PendingKey) -> Option<PendingSends> {
        self.kept.remove(key).map(|(_, sends)| sends)
    }

    fn clear(&mut self) {
        self.kept.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.kept.len()
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.kept.is_empty()
    }

    #[cfg(test)]
    fn keys(&self) -> impl Iterator<Item = &PendingKey> {
        self.kept.keys()
    }
}

impl ChatSession {
    /// The conversation the bridge names after opening or redialing
    /// (`Ev::Conversation`) takes back what it left unsent. What was left
    /// where no conversation could be named (an older bridge, or Codex
    /// gone) comes back too, given up rather than sent.
    fn bind_codex(&mut self, id: &str, pending: &mut PendingChats) {
        if self.model.binding().is_some() {
            self.leave_codex(pending);
        }
        let mut restored = false;
        // The named one last: its binding stands.
        for binding in [None, Some(id.to_owned())] {
            if let Some(sends) = pending.remove(&(self.server.clone(), self.pane, self.agent.clone(), binding)) {
                sends.restore(&mut self.model);
                restored = true;
            }
        }
        if restored {
            self.model.reconnecting();
        }
    }

    fn leave_codex(&mut self, pending: &mut PendingChats) {
        let mut old = std::mem::replace(&mut self.model, ChatModel::new(self.pane, &self.agent));
        // A chat cleared by its bridge ("") follows no conversation.
        let binding = old.binding().filter(|id| !id.is_empty()).map(str::to_owned);
        if binding.is_none() {
            // An older bridge cannot confirm the thread on a later open.
            old.ended(false, "the Codex conversation was closed");
        }
        if let Some(sends) = old.into_pending_sends() {
            pending.insert((self.server.clone(), self.pane, self.agent.clone(), binding), sends);
        }
        self.touch_pending = true;
    }
}

#[derive(serde::Serialize)]
struct ChatPublication<T> {
    subscription: u64,
    revision: u64,
    value: T,
}

/// A chat left, kept a while (`CHAT_KEPT_FOR`): opened again, what it held
/// is on show at once -- and, while its channel is still open (`channel`),
/// as it is now, with nothing to open again.
struct KeptChat {
    pane: u32,
    agent: String,
    /// The server it is of (`App::server_id`): a pane of the same number
    /// on another (or on one started anew) is another agent.
    server: Option<String>,
    left: Instant,
    model: ChatModel,
    /// The opening whose channel is still open, its lines still taken in;
    /// and when it was opened.
    channel: Option<(u64, Instant)>,
}

/// The surface currently lent, if any.
struct Target {
    generation: u64,
    /// The shell's native layer or window, kept so the GPU state can be
    /// remade on it without a fresh attach.
    layer: usize,
    width: u32,
    height: u32,
    scale: f64,
}

#[derive(Default)]
struct Stats {
    attaches: u64,
    detaches: u64,
    resizes: u64,
    frames: u64,
    frames_requested: u64,
    errors: u64,
    last_error: String,
    last_frame_us: u128,
    generation: u64,
    phase: u64,
    width: u32,
    height: u32,
    scale: f64,
    bytes_in: u64,
    inputs_sent: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Conn {
    Idle,
    Connecting,
    Attaching,
    Ready,
    Disconnected(String),
}

#[derive(Default)]
struct ConnectionCheck {
    since: Option<Instant>,
    next: Option<Instant>,
    ready: bool,
    reported: (&'static str, bool),
}

impl ConnectionCheck {
    /// Prefer the terminal's own traffic. Only an idle connection needs
    /// an extra read, and only one can be outstanding.
    fn terminal(&mut self, now: Instant, link: &SshLink, pane: usize, limit_ms: f64) -> Result<bool, Unanswered> {
        let since = *self.since.get_or_insert(now);
        let answer = link.terminal_answer();
        let mut valid = answer.filter(|(_, ok)| *ok).map(|(at, _)| at + READY_FOR);
        let timeout = Duration::from_millis(limit_ms as u64);
        let mut waiting = link.terminal_deadline(since, timeout);
        let probe = answer.map_or(now, |(at, _)| at + CHECK_PANE_AFTER);
        if waiting.is_none() && now >= probe {
            link.check_pane(pane);
            waiting = Some((now, now + timeout));
        }
        let next = if let Some((sent, limit)) = waiting {
            // An unanswered thread switch or keystroke takes precedence
            // over other replies. Do not charge a suspended app for time
            // away, or abandon a large response still coming in.
            valid = valid.map(|until| until.min(sent + READY_FOR));
            if now >= limit {
                return Err(Unanswered { what: "the terminal request", limit_ms });
            }
            limit
        } else {
            probe
        };
        let fresh = valid.filter(|until| *until > now);
        self.next = Some(fresh.map_or(next, |until| until.min(next)));
        Ok(fresh.is_some())
    }
}

struct PendingSubmission {
    request: String,
    sent: Instant,
    probed: bool,
}

struct UploadStart {
    owner: UploadOwner,
    /// A folder picked in Files belongs to this particular connection.
    connection: Option<String>,
}

/// Never use a pathname from the composer as authority to remove a file.
/// The receipt comes from a chat upload on a pinned host and account.
#[derive(PartialEq, Eq)]
struct UploadOwner {
    host: String,
    port: u16,
    user: String,
    fingerprint: String,
}

enum DraftUpload {
    Uploading {
        owner: Option<UploadOwner>,
        discard: bool,
        /// All bytes have been sent. The final path may still be in flight.
        sent_all: bool,
    },
    Ready(Option<UploadOwner>, crate::ssh::DraftFile),
    Removing(u64),
}

struct State {
    cmd_tx: Sender<Cmd>,
    /// Screen geometry for a host listed before its terminal is opened.
    list_viewport: Option<(u32, u32, f64)>,
    /// The GPU state until the App takes it over.
    gpu: Option<Gpu>,
    /// A hidden renderer has submitted its last uploads and awaits completion.
    gpu_poll_at: Option<Instant>,
    app: Option<Rc<MobileApp>>,
    /// The App's connection was down when last told (`report_link`).
    link_down: bool,
    check: ConnectionCheck,
    /// The other address of the host's the connection went through, as
    /// last told the shell (`set_via`).
    via: Option<String>,
    /// Whether QUIC carries the connection, as last told the shell
    /// (`set_quic`).
    quic: bool,
    target: Option<Target>,
    next_generation: u64,
    /// One per link made; a network event from an older one is dropped.
    link_serial: u64,
    /// A handshake is on the wire: a surface that comes and goes
    /// meanwhile must not start a second one over the same lease.
    attaching: bool,
    /// How long a handshake, and the App's own asks once attached
    /// (`App::set_answer_limit_ms`), may wait for the server's answers
    /// before the link is dropped and dialled again (`answered_within`);
    /// shorter in tests.
    answer_limit_ms: f64,
    animating: bool,
    stats: Stats,
    notify: Arc<dyn Notify>,
    pool: LocalPool,
    platform: Rc<MobilePlatform>,
    link: Option<SshLink>,
    fonts: Option<Rc<FontSet>>,
    glyph_platform: Option<thinkterm_web::raster::Platform>,
    size_pt: f64,
    device_id: String,
    conn: Conn,
    status: String,
    composing: bool,
    /// The pane each upload under way was started from, where its path is
    /// pasted once it lands, and the server it is on (`App::server_id`
    /// then): a pane id is another terminal's once the server has started
    /// anew, which a reconnect of the App's own can meet. An entry goes
    /// when its upload ends.
    upload_panes: std::collections::HashMap<u64, (thinkterm_proto::PaneId, Option<String>)>,
    /// Authorize a late file only for the verified login that selected it.
    upload_hosts: std::collections::HashMap<u64, UploadStart>,
    /// The link's dial each upload under way went on (`SshLink::upload`):
    /// it ends as that dial's connection does, not as one before or after
    /// it does. An entry goes when its upload ends.
    upload_dials: std::collections::HashMap<u64, u64>,
    draft_uploads: std::collections::HashMap<u64, DraftUpload>,
    /// The tab the App before zoomed for want of room, and the server it
    /// is on: handed to the next App on that server, which puts it back
    /// when it leaves it (`App::one_pane_zoomed`).
    one_pane_zoomed: Option<(String, (thinkterm_proto::TabId, thinkterm_proto::PaneId))>,
    /// The scheme the server last said was its own, and which server:
    /// what the next App on that server draws with until it says it again
    /// (`App::assume_server_palette`).
    server_palette: Option<(String, wezterm_term::color::ColorPalette)>,
    observed_runs: Option<thinkterm_web::tree::ObservedRuns>,
    /// The shell's preferences, applied to each App as it is made.
    settings: Vec<(String, String)>,
    /// The chosen scheme's colours as JSON, applied to every App made.
    palette: Option<String>,
    /// The scheme for a host that chose none, and the one such a host's
    /// palette may be besides the built-in (`Cmd::SetFallbackPalette`),
    /// as JSON; applied to every App made.
    fallback: Option<String>,
    /// In the dark iOS still needs "host-scheme" for its chrome, without
    /// substituting a fallback for the host's own colours.
    unchosen: Option<String>,
    /// A scheme was chosen while the terminal was off screen or the link
    /// down, when the App tells the server nothing of it: told when it is
    /// shown again over a link that is up (`tell_palette`).
    palette_untold: bool,
    /// Where the views and rows go for the shell to read (`Core::views`).
    published: Arc<Mutex<Published>>,
    /// The shell reads the views there; until it does, none are made.
    views_read: Arc<AtomicBool>,
    /// The size of the frame last drawn, for the shell (`Core::drawn_size`).
    drawn: Arc<AtomicU64>,
    /// Something the views show changed since they were last made.
    views_dirty: Rc<Cell<bool>>,
    /// The chat on show, if any (`Cmd::Chat`).
    chat: Option<ChatSession>,
    /// Openings of a chat's channel so far: each is numbered, and only the
    /// latest one's lines count.
    chat_openings: u64,
    /// Until the bridge acknowledges this request, the editor cannot
    /// submit again. A slow agent reply has no bearing on this receipt.
    pending_submission: Option<PendingSubmission>,
    /// Chats left a while ago, newest last.
    chats_kept: Vec<KeptChat>,
    pending_sends: PendingChats,
    /// The chat's channel ended by itself: when it is opened again, how
    /// long the wait after that, and how many tries were made.
    chat_redial_at: Option<Instant>,
    chat_redial_wait: Duration,
    chat_redial_tries: u32,
    /// Where the last connect went, for a failed dial to be made again.
    ssh: Option<SshParams>,
    /// A failed dial is made again by itself: from a connect until a
    /// disconnect asked for.
    redialing: bool,
    /// When it is, and how long the wait after it, and how many were made.
    redial_at: Option<Instant>,
    /// The last dial failed in a way that fails again (the login refused,
    /// the host's key changed): not made again until a connect, whatever
    /// the network does.
    redial_lasting: bool,
    redial_wait: Duration,
    redial_tries: u32,
    /// The bridge said something the chat on show has not been sent yet.
    chat_owed: Option<ViewChange>,
    chat_made: Instant,
    /// The panes whose agent waits on the person, as last told the shell
    /// (`report_agents`), with what it was told the agent waits for.
    agents_waiting: std::collections::HashMap<u32, String>,
    /// Those told as waiting before the shell let the connection go: told
    /// again on the next, as told already ("again"), while they wait for
    /// the same.
    agents_waited: std::collections::HashMap<u32, String>,
    /// The agents' runs of work, for "agent_finished".
    agent_runs: AgentRuns,
    /// The server those panes are of (`App::server_id`): another's, or one
    /// started anew, has panes of the same numbers that are other agents.
    agents_server: Option<String>,
    /// The App's views changed since the agents were last looked at.
    agents_dirty: Rc<Cell<bool>>,
    /// The notifications programs asked for since they were last told
    /// (`report_notices`): by pane, the title and what was said.
    notices: Rc<RefCell<Vec<(usize, Option<String>, String)>>>,
    /// What each pane's program said last, and when (`report_notices`).
    notices_said: std::collections::HashMap<usize, (String, Instant)>,
    /// The search as the shell was last told of it (`report_search`).
    search_told: Option<thinkterm_web::search::SearchStatus>,
    /// What the search bar looks for while it is open (`Cmd::Search`):
    /// run again on the pane in front when it has no search of its own.
    search_wanted: Option<(String, bool)>,
    /// ThinkTerm's install on the host, or its update, under way or just
    /// done (`install`): its sheet, the way to answer it while it runs,
    /// and whether the sheet was closed meanwhile.
    install: Option<Installing>,
    /// The last install's number.
    install_serial: u64,
    /// The install's sheet changed since the shell was told.
    install_dirty: bool,
    /// The shell's text input reads the rows: keep them current.
    screen_wanted: bool,
    terminal_covered: bool,
    /// The views are on show without the terminal (`Cmd::ListViews`): they
    /// are made off screen too.
    views_listed: bool,
    layout_polled: Instant,
    /// The shell groups projects by repository (`Cmd::WantRepos`); every
    /// App of this connection is told.
    repos_wanted: bool,
    /// The tab icon cards on show, shared with the shell's thread, which
    /// draws them: the built-in ones, then the host's (`Net::TabIcons`).
    icons: Arc<icons::Shown>,
    /// Last endpoint (address, port, user). Retain it across disconnects
    /// for the icon cache and host-key invalidation, without retaining a login.
    last_host: Option<(String, u16, String)>,
    last_pin: Option<String>,
    /// A frame was painted since: the rows may have changed.
    screen_dirty: bool,
    /// The shell just asked for the rows: the next made go out as new.
    screen_fresh: bool,
    views_made: Instant,
    /// The server status page's channels (`monitor`).
    monitor: crate::monitor::Monitor,
    /// What the files page asked, and where it was.
    files: Page,
}

/// The core is a Rust thread, so UIKit does not drain autoreleased Metal
/// and Objective-C temporaries for it between frames.
pub(crate) fn with_autorelease_pool<T>(work: impl FnOnce() -> T) -> T {
    #[cfg(target_vendor = "apple")]
    {
        objc2::rc::autoreleasepool(|_| work())
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        work()
    }
}

pub fn run(
    cmd_tx: Sender<Cmd>,
    rx: Receiver<Cmd>,
    notify: Box<dyn Notify>,
    published: Arc<Mutex<Published>>,
    views_read: Arc<AtomicBool>,
    icons: Arc<icons::Shown>,
    drawn: Arc<AtomicU64>,
) {
    let mut state = State::new(cmd_tx, notify, published, views_read, icons, drawn);
    state.notify.on_log("core thread up".into());
    state.set_status("idle");

    loop {
        let event = rx.recv_timeout(state.wait(Instant::now()));
        if matches!(event, Ok(Cmd::Shutdown) | Err(RecvTimeoutError::Disconnected)) {
            break;
        }
        with_autorelease_pool(|| {
            if let Ok(cmd) = event {
                state.handle(cmd);
            } else if state.app.is_none() && state.animating {
                state.stats.phase = state.stats.phase.wrapping_add(1);
                state.request_frame();
            }
            state.pool.run_until_stalled();
            state.platform.fire_due();
            state.poll_idle_gpu();
            state.poll_layout_if_due();
            state.pool.run_until_stalled();
            state.check_session(Instant::now());
            state.report_link();
            state.report_agents();
            state.report_notices();
            state.report_search();
            state.report_install();
            state.publish_chat_owed();
            state.redial_if_due();
            state.chat_redial_if_due();
            state.expire_kept_chats();
            if state.monitor.deadline().is_some_and(|due| Instant::now() >= due) {
                state.monitor.expire(state.link.as_ref());
            }
            state.publish_views();
        });
    }
    state.disconnect();
    state.notify.on_log("core thread down".into());
}

impl State {
    fn new(
        cmd_tx: Sender<Cmd>,
        notify: Box<dyn Notify>,
        published: Arc<Mutex<Published>>,
        views_read: Arc<AtomicBool>,
        icons: Arc<icons::Shown>,
        drawn: Arc<AtomicU64>,
    ) -> Self {
        let pool = LocalPool::new();
        let notify: Arc<dyn Notify> = Arc::from(notify);
        let platform = Rc::new(MobilePlatform::new(pool.spawner(), Arc::clone(&notify)));
        Self {
            cmd_tx,
            list_viewport: None,
            gpu: None,
            gpu_poll_at: None,
            app: None,
            link_down: false,
            check: ConnectionCheck::default(),
            via: None,
            quic: false,
            target: None,
            next_generation: 1,
            link_serial: 0,
            attaching: false,
            answer_limit_ms: thinkterm_web::attach::ANSWER_LIMIT_MS,
            animating: false,
            stats: Stats::default(),
            notify,
            pool,
            platform,
            link: None,
            fonts: None,
            glyph_platform: None,
            size_pt: 11.0,
            device_id: String::new(),
            conn: Conn::Idle,
            status: String::new(),
            composing: false,
            upload_panes: Default::default(),
            upload_hosts: Default::default(),
            upload_dials: Default::default(),
            draft_uploads: Default::default(),
            one_pane_zoomed: None,
            server_palette: None,
            observed_runs: None,
            settings: Vec::new(),
            palette: None,
            fallback: None,
            unchosen: None,
            palette_untold: false,
            published,
            views_read,
            drawn,
            views_dirty: Rc::new(Cell::new(true)),
            chat: None,
            chat_openings: 0,
            pending_submission: None,
            chats_kept: Vec::new(),
            pending_sends: Default::default(),
            chat_redial_at: None,
            chat_redial_wait: CHAT_REDIAL_FIRST,
            chat_redial_tries: 0,
            chat_owed: None,
            chat_made: Instant::now(),
            ssh: None,
            redialing: false,
            redial_at: None,
            redial_lasting: false,
            redial_wait: REDIAL_FIRST,
            redial_tries: 0,
            agents_waiting: Default::default(),
            agent_runs: AgentRuns::default(),
            agents_waited: std::collections::HashMap::new(),
            agents_server: None,
            agents_dirty: Rc::new(Cell::new(false)),
            notices: Rc::new(RefCell::new(Vec::new())),
            notices_said: std::collections::HashMap::new(),
            search_told: None,
            search_wanted: None,
            install: None,
            install_serial: 0,
            install_dirty: false,
            screen_wanted: false,
            terminal_covered: false,
            views_listed: false,
            layout_polled: Instant::now(),
            repos_wanted: false,
            icons,
            last_host: None,
            last_pin: None,
            screen_dirty: false,
            screen_fresh: false,
            views_made: Instant::now(),
            monitor: Default::default(),
            files: Default::default(),
        }
    }

    /// How long the loop may sleep: until a timer is due, a frame of the
    /// idle drawing, or the views owed, which are owed only on show (off
    /// screen they wait, `publish_views`, and the loop with them).
    fn wait(&self, now: Instant) -> Duration {
        let mut wait = Duration::from_secs(3600);
        if self.animating && self.target.is_some() && self.app.is_none() {
            wait = Duration::from_millis(100);
        }
        if let Some(due) = self.platform.next_deadline() {
            wait = wait.min(due.saturating_duration_since(now));
        }
        if let Some(due) = self.gpu_poll_at {
            wait = wait.min(due.saturating_duration_since(now));
        }
        if let Some(due) = self.next_layout_poll() {
            wait = wait.min(due.saturating_duration_since(now));
        }
        if let Some(due) = self.check.next {
            wait = wait.min(due.saturating_duration_since(now));
        }
        if let Some(due) = self.monitor.deadline() {
            wait = wait.min(due.saturating_duration_since(now));
        }
        for kept in &self.chats_kept {
            let ttl = if kept.channel.is_some() { CHANNEL_KEPT_FOR } else { CHAT_KEPT_FOR };
            wait = wait.min((kept.left + ttl).saturating_duration_since(now));
        }
        if self.chat_owed.is_some() {
            wait = wait.min((self.chat_made + CHAT_EVERY).saturating_duration_since(now));
        }
        if let Some(at) = self.redial_at {
            wait = wait.min(at.saturating_duration_since(now));
        }
        if let Some(at) = self.chat_redial_at {
            wait = wait.min(at.saturating_duration_since(now));
        }
        // Only while the agents can be looked at (`report_agents`): until
        // then a run that ended waits with them.
        if self.app.as_ref().is_some_and(|app| app.agents_known()) {
            if let Some(due) = self.agent_runs.next_due() {
                wait = wait.min(due.saturating_duration_since(now));
            }
        }
        let owed = self.views_dirty.get() || (self.screen_dirty && self.screen_wanted);
        if owed && (self.platform.shown() || (self.views_listed && self.views_dirty.get())) {
            wait = wait.min((self.views_made + VIEWS_EVERY).saturating_duration_since(now));
        }
        wait
    }

    fn observed(&self) -> bool {
        self.platform.shown() || self.views_listed || self.monitor.visible()
    }

    /// A terminal, its list or its monitor coming back should never have
    /// to wait out the longer retry delay for an unattended host.
    fn observation_changed(&mut self) {
        network::note(|s| s.views_hidden(!self.platform.shown() && !self.views_listed));
        let observed = self.observed();
        if let Some(app) = &self.app {
            app.set_views_observed(observed);
        } else if observed && self.redial_wait > REDIAL_MOST {
            self.redial_wait = REDIAL_FIRST;
            if self.redial_at.is_some() {
                self.redial_at = Some(Instant::now());
            }
        }
    }

    /// Poll for titles whose changes the server does not push, less often
    /// when only the thread list is shown.
    fn next_layout_poll(&self) -> Option<Instant> {
        if self.conn != Conn::Ready || self.link_down {
            return None;
        }
        let interval = if self.platform.shown() {
            TERMINAL_LAYOUT_EVERY
        } else if self.views_listed {
            LIST_LAYOUT_EVERY
        } else {
            return None;
        };
        Some(self.layout_polled + interval)
    }

    fn poll_layout_if_due(&mut self) {
        if self.next_layout_poll().is_some_and(|due| Instant::now() >= due) {
            self.refresh_layout();
        }
    }

    fn refresh_layout(&mut self) {
        self.layout_polled = Instant::now();
        if let Some(app) = &self.app {
            app.refresh_layout();
        }
    }

    /// Hand the shell what changed, at most once a frame: the views after
    /// a change the App reported, the rows after a paint while they are
    /// wanted. Everything is made before the lock, which the shell takes
    /// every frame. Called between commands, never from inside the App,
    /// whose state the views borrow.
    fn publish_views(&mut self) {
        if !self.platform.shown() && !self.views_listed {
            // Nobody looks at a terminal off screen (the app in the back,
            // another host's in front): what changed is made once it is
            // back. A list of its threads is looked at, and kept current.
            return;
        }
        let views_dirty = self.views_dirty.get();
        if !self.screen_wanted || !self.platform.shown() {
            // Rows nobody reads are not made at each paint.
            self.screen_dirty = false;
        }
        if !views_dirty && !self.screen_dirty {
            return;
        }
        let now = Instant::now();
        if now < self.views_made + VIEWS_EVERY {
            return;
        }
        self.views_dirty.set(false);
        self.touch_loaded_chat();
        self.screen_dirty = false;
        self.views_made = now;
        let views = (views_dirty && self.views_read.load(Ordering::Relaxed)).then(|| self.view_set());
        // A change of view (another pane focused) changes the rows too.
        let rows = (self.screen_wanted && self.platform.shown()).then(|| self.screen_json());
        let fresh = std::mem::take(&mut self.screen_fresh);
        let mut screen_changed = false;
        let mut views_changed = views_dirty;
        if let Ok(mut published) = self.published.lock() {
            if let Some(mut views) = views {
                views.revision = published.views.revision;
                views.connection = published.views.connection;
                // Under chat, a timer or layout push can mark the same
                // views dirty again. Keep the display link asleep and
                // skip another copy of all nine strings across the FFI.
                let icons = self.icons.revision();
                if self.terminal_covered && !self.screen_wanted
                    && published.view_icons == Some(icons) && published.views == views {
                    views_changed = false;
                } else {
                    views.revision += 1;
                    published.views = views;
                    published.view_icons = Some(icons);
                }
            }
            if let Some(rows) = rows {
                if fresh || rows != published.screen {
                    published.screen = rows;
                    published.screen_revision += 1;
                    screen_changed = true;
                }
            }
        }
        // Either notification wakes the reader. Rows alone need no view reload.
        if views_changed {
            self.notify.on_change();
        } else if screen_changed {
            self.notify.on_published("screen_changed".into(), String::new());
        }
    }

    /// Retire the last listing before the shell hears "pane" or "up".
    /// A reattach can reuse the same App and link serial. The next listing
    /// may be a while coming, particularly for a host off screen.
    fn begin_view_connection(&mut self) {
        network::note(|s| s.attached());
        if let Ok(mut published) = self.published.lock() {
            published.view_icons = None;
            published.views = ViewSet {
                revision: published.views.revision + 1,
                connection: published.views.connection + 1,
                ..ViewSet::default()
            };
        }
        self.views_dirty.set(true);
    }

    /// A green dot needs a recent answer from the mux and, for an open
    /// chat, its bridge. Keep the last listing available while checking.
    fn check_session(&mut self, now: Instant) {
        self.check.next = None;
        let chat_ready = self.chat.as_ref().is_some_and(|chat| {
            chat.model.history_ready() && self.chat_accepts(chat.model.binding())
        });
        let mut ready = match (&self.app, &self.link) {
            (Some(app), Some(link))
                if (self.platform.shown() || self.views_listed)
                    && self.conn == Conn::Ready && app.connected() && link.is_open() =>
            {
                match self.check.terminal(now, link, app.focused_pane(), self.answer_limit_ms) {
                    Ok(fresh) => fresh && (self.chat.is_none() || chat_ready),
                    Err(err) => {
                        app.on_close(err.to_string());
                        link.shutdown_unanswered();
                        false
                    }
                }
            }
            _ => {
                self.check.since = None;
                false
            }
        };
        if let (Some(submission), Some(next)) = (&mut self.pending_submission, &mut self.check.next) {
            let until = submission.sent + READY_FOR;
            if now < until {
                *next = (*next).min(until);
            } else {
                // SSH may have stopped carrying chat while QUIC still
                // answers. Check once, without resending the message.
                if !submission.probed {
                    submission.probed = true;
                    self.probe_session();
                }
                ready = false;
            }
        }
        {
            let reason = if ready {
                "ready"
            } else if !self.platform.shown() && !self.views_listed {
                "unobserved"
            } else if self.check.next.is_none() {
                match self.conn {
                    Conn::Connecting => "dial",
                    Conn::Attaching => "attaching",
                    _ => "offline",
                }
            } else if self.pending_submission.as_ref().is_some_and(|s| now >= s.sent + READY_FOR) {
                "receipt"
            } else if self.chat.is_some() && !chat_ready {
                if self.chat.as_ref().is_some_and(|chat| chat.model.has_problem()) { "chat_error" } else { "chat_wait" }
            } else {
                "mux_wait"
            };
            if self.check.reported != (reason, chat_ready) {
                self.check.reported = (reason, chat_ready);
                network::note(|s| {
                    if chat_ready {
                        s.chat_ready();
                    } else if reason == "chat_error" {
                        s.chat_end(Some("agent error"));
                    }
                    s.readiness(reason);
                });
            }
        }
        if ready != self.check.ready {
            self.check.ready = ready;
            self.notify.on_published("ready".into(), ready.to_string());
        }
    }

    /// The App's connection went down -- redialing by itself, or left for
    /// the user -- or came back: the shell hears at once, on screen or off
    /// (`Notify::on_published`, "link"), where the views wait for the
    /// screen. What keeps a phone's connections up while the app is away
    /// goes by it (Android's `ConnectionService`).
    fn report_link(&mut self) {
        let down = self.app.as_ref().is_some_and(|app| !app.connected());
        if down != self.link_down {
            self.link_down = down;
            // What the agents do meanwhile is not seen: one found stopped
            // after is no news of a run whose end nobody saw.
            if down {
                self.agent_runs.lost_sight();
                // The chat's channel went with the connection -- one the
                // App gave up on too, whose own end may come only after the
                // next dial is up, and then cuts nothing: said as
                // reconnecting now, what is said meanwhile is held for its
                // opening on the next connection. Sent under this opening,
                // it would go out on the next connection, where nothing
                // reads it.
                if self.chat.is_some() {
                    let reason = self.app.as_ref().and_then(|app| app.lost_because()).unwrap_or_default();
                    self.chat_cut(&reason);
                    self.publish_chat();
                }
            }
            // The reattach handshake retrieves the current layout itself.
            self.layout_polled = Instant::now();
            if !down && self.app.is_some() {
                self.begin_view_connection();
            }
            let said = if down { "down" } else { "up" };
            self.notify.on_published("link".into(), said.into());
            if !down && self.app.is_some() {
                self.resume_chat();
            }
        }
    }

    /// An agent that has begun to wait on the person, one that no longer
    /// does, and one that finished its work: told the shell on screen or
    /// off (`Notify::on_published`, "agent_waiting", "agent_resumed" and
    /// "agent_finished"), for a notification while the app is away
    /// (Android's) and a banner in it while it is not.
    fn report_agents(&mut self) {
        let Some(app) = self.app.clone() else {
            return;
        };
        // A new connection (a redial) knows of no agent until the host has
        // told: none has stopped waiting, nor begun to, before that. What
        // changed meanwhile is looked at once it has.
        if !app.agents_known() {
            return;
        }
        if self.agents_dirty.replace(false) {
            self.note_agents(&app);
        }
        self.report_finished(&app);
    }

    fn note_agents(&mut self, app: &MobileApp) {
        if let Some(server) = app.server_id() {
            if self.agents_server.as_ref() != Some(&server) {
                self.forget_agents();
                self.agents_server = Some(server);
            }
        }
        let view = app.agents_view();
        if app.connected() {
            if let Some(chat) = self.chat.as_ref().filter(|chat| chat.agent == "codex") {
                let present = view.rows.iter().any(|row| row.pane as u32 == chat.pane && row.agent_id == "codex");
                self.codex_presence(present);
            }
        }
        let states: Vec<(u32, &str)> = view.rows.iter().map(|row| (row.pane as u32, row.state)).collect();
        self.agent_runs.note(&states, Instant::now());
        let mut waiting = std::collections::HashMap::new();
        for row in &view.rows {
            let pane = row.pane as u32;
            if row.state != "blocked" {
                continue;
            }
            if let Some(told) = self.agents_waiting.remove(&pane) {
                waiting.insert(pane, told);
                continue;
            }
            let mut told = self.agent_told(app, row);
            let detail = told["detail"].as_str().unwrap_or_default().to_string();
            // Told before the connection was let go, waiting for the same:
            // a notification again, but no news for a banner.
            if self.agents_waited.get(&pane) == Some(&detail) {
                told["again"] = true.into();
            }
            self.notify.on_published("agent_waiting".into(), told.to_string());
            waiting.insert(pane, detail);
        }
        for pane in std::mem::replace(&mut self.agents_waiting, waiting).into_keys() {
            self.notify.on_published("agent_resumed".into(), pane.to_string());
        }
        self.agents_waited.clear();
    }

    /// The agents that stopped working and stayed stopped: told as
    /// finished, when they had worked long enough for that to be news.
    fn report_finished(&mut self, app: &MobileApp) {
        let due = self.agent_runs.finished(Instant::now());
        if due.is_empty() {
            return;
        }
        let view = app.agents_view();
        for pane in due {
            let Some(row) = view.rows.iter().find(|row| row.pane as u32 == pane && agent_ended(row.state)) else {
                continue;
            };
            let mut told = self.agent_told(app, row);
            told["state"] = row.state.into();
            self.notify.on_published("agent_finished".into(), told.to_string());
        }
    }

    /// How a search of the scrollback stands, told the shell's search bar
    /// as it changes (`Notify::on_published`, "search": `{"count", "current",
    /// "searching"}`, or empty once there is none).
    fn report_search(&mut self) {
        // The bar still open over a pane with no search: another pane came
        // to the front, or the connection came back as a new App.
        if let (Some(app), Some((text, case_sensitive))) = (self.app.as_ref(), self.search_wanted.as_ref()) {
            if app.search_status().is_none() {
                app.search(text, *case_sensitive);
            }
        }
        let status = self.app.as_ref().and_then(|app| app.search_status());
        if status == self.search_told {
            return;
        }
        let said = status.as_ref().map(json).unwrap_or_default();
        self.search_told = status;
        self.notify.on_published("search".into(), said);
    }

    /// The install's sheet, told the shell as it changes
    /// (`Notify::on_published`, "host_install": `install::Sheet::json`, or
    /// empty once there is none).
    fn report_install(&mut self) {
        if !std::mem::take(&mut self.install_dirty) {
            return;
        }
        let said = self
            .install
            .as_ref()
            .filter(|install| !install.closed)
            .map(|install| install.sheet.json().to_string())
            .unwrap_or_default();
        self.notify.on_published("host_install".into(), said);
    }

    fn install_start(&mut self, update: bool, version: String) {
        self.install_dirty = true;
        // The one under way is shown again rather than a second begun.
        if let Some(install) = self.install.as_mut().filter(|install| install.sheet.done().is_none()) {
            install.closed = false;
            return;
        }
        self.install_serial += 1;
        let id = self.install_serial;
        let mut sheet = crate::install::Sheet::new(id, update, version.clone());
        let Some(params) = self.ssh.clone() else {
            sheet.event(crate::install::Event::Line("No host has been dialled.".into()));
            sheet.event(crate::install::Event::Done(crate::install::Done::Failed(crate::install::Why::Error)));
            self.install = Some(Installing { sheet, replies: None, closed: false });
            return;
        };
        let job = crate::install::Job {
            update,
            version,
            host: params.host.clone(),
            remote_command: !params.remote_command.trim().is_empty(),
        };
        let tx = self.cmd_tx.clone();
        let replies = crate::ssh::spawn_install(
            params,
            job,
            Box::new(move |event| {
                let _ = tx.send(Cmd::InstallEvent { id, event });
            }),
        );
        self.install = Some(Installing { sheet, replies: Some(replies), closed: false });
    }

    fn install_event(&mut self, id: u64, event: crate::install::Event) {
        let Some(install) = self.install.as_mut().filter(|install| install.sheet.id == id) else {
            return;
        };
        let finished = matches!(event, crate::install::Event::Done(_));
        if let crate::install::Event::Done(done) = &event {
            self.notify.on_log(format!("host install {id}: {done:?}"));
        }
        // Out of sight, a question has no one to answer it: no (an old
        // server left running).
        if install.closed && matches!(event, crate::install::Event::Ask { .. } | crate::install::Event::AskRestart) {
            if let Some(replies) = &install.replies {
                let _ = replies.send(crate::install::Reply::No);
            }
        }
        install.sheet.event(event);
        if finished {
            install.replies = None;
            // Closed while it could not stop: gone now it has.
            if install.closed {
                self.install = None;
            }
        }
        self.install_dirty = true;
    }

    /// The sheet closed. A job still running is kept, out of sight, to
    /// its end: told no while it may still stop, its questions answered
    /// no, an old server left running; opened again before then, it shows
    /// again, and no second job starts beside it. One that has ended goes.
    fn install_close(&mut self) {
        self.install_dirty = true;
        let Some(install) = self.install.as_mut() else {
            return;
        };
        let Some(replies) = &install.replies else {
            self.install = None;
            return;
        };
        // The job may be past stopping already, the sheet not yet told;
        // it does not take this no for its last question
        // (`install::run`).
        if install.sheet.may_stop() {
            let _ = replies.send(crate::install::Reply::No);
        }
        install.closed = true;
    }

    /// The notifications programs asked for (OSC 9, OSC 777), told the
    /// shell as an agent's word is (`Notify::on_published`,
    /// "program_notice", the same fields): a banner while the app is in
    /// front, a notification while it is away (Android's). The newest of
    /// a pane's alone, and none from a pane an agent runs in: the agent's
    /// own word says it (`report_agents`), and twice would be noise.
    fn report_notices(&mut self) {
        let queued = std::mem::take(&mut *self.notices.borrow_mut());
        let Some(app) = self.app.clone() else {
            return;
        };
        let mut newest: Vec<(usize, Option<String>, String)> = Vec::new();
        for notice in queued.into_iter().rev() {
            if !newest.iter().any(|(pane, ..)| *pane == notice.0) {
                newest.insert(0, notice);
            }
        }
        for (pane, title, body) in newest {
            let named = app.pane_named(pane);
            if named.agent {
                continue;
            }
            let title = title.map(|title| notice_text(&title)).filter(|title| !title.is_empty());
            let body = notice_text(&body);
            if title.is_none() && body.is_empty() {
                continue;
            }
            let said = format!("{}\n{body}", title.as_deref().unwrap_or_default());
            if notice_repeats(&mut self.notices_said, pane, said, Instant::now()) {
                continue;
            }
            let pane = pane as u32;
            let told = serde_json::json!({
                "pane": pane,
                "agent": "",
                "name": title.unwrap_or_else(|| notice_text(&named.title)),
                "place": named.place,
                "thread": named.thread,
                "detail": body,
                "chat": false,
                "card": null,
                "seen": self.agent_seen(&app, pane),
            });
            self.notify.on_published("program_notice".into(), told.to_string());
        }
    }

    /// What the shell is told of the agent in `row`: who and where it is,
    /// what it said, and whether the person is looking at it already (its
    /// pane in front on this screen, or its chat).
    fn agent_told(&self, app: &MobileApp, row: &thinkterm_web::agents::AgentRow) -> serde_json::Value {
        let pane = row.pane as u32;
        let said: Vec<&str> = [row.kind.as_deref(), row.said.as_deref()]
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .collect();
        let detail = if said.is_empty() { row.title.clone() } else { said.join(" · ") };
        let seen = self.agent_seen(app, pane);
        serde_json::json!({
            "pane": pane,
            "agent": row.agent_id,
            "name": row.name,
            "place": row.place,
            "thread": row.thread,
            "detail": detail,
            "chat": row.chat,
            // The card its tab shows (its maker's logo, or its own card),
            // which the phone draws as the Agents panel's row does.
            "card": row.pane_card,
            "seen": seen,
        })
    }

    /// Whether the person is looking at the agent in `pane` already: its
    /// pane in front on this screen, or its chat.
    fn agent_seen(&self, app: &MobileApp, pane: u32) -> bool {
        self.platform.shown()
            && match &self.chat {
                Some(chat) => chat.pane == pane,
                None => !self.terminal_covered && app.focused_pane() as u32 == pane,
            }
    }

    /// Every agent told as waiting is told as no longer: its notification
    /// goes. What the others were doing is of the server left.
    fn forget_agents(&mut self) {
        for pane in std::mem::take(&mut self.agents_waiting).into_keys() {
            self.notify.on_published("agent_resumed".into(), pane.to_string());
        }
        self.agents_waited.clear();
        self.agent_runs.clear();
    }

    fn publish_submission(&self, request: &str, accepted: bool) {
        let result = serde_json::json!({"request": request, "accepted": accepted});
        self.notify.on_published("chat_submission".into(), result.to_string());
    }

    /// The host's answer to the submission waiting on it: taken or refused.
    fn end_submission(&mut self, accepted: bool) {
        if let Some(submission) = self.pending_submission.take() {
            self.publish_submission(&submission.request, accepted);
        }
    }

    /// The submission waiting on the host ends with no answer from it (the
    /// chat closed or opened anew, its channel or the connection went, it
    /// was bound anew): it went towards the host, and may have got there.
    /// Not taken as far as the phone knows, so its words come back -- as
    /// ones that may have been sent (`maybe_sent`), not to be sent twice
    /// unawares.
    fn end_submission_unanswered(&mut self) {
        if let Some(submission) = self.pending_submission.take() {
            let result = serde_json::json!({"request": submission.request, "accepted": false, "maybe_sent": true});
            self.notify.on_published("chat_submission".into(), result.to_string());
        }
    }

    fn chat_accepts(&self, binding: Option<&str>) -> bool {
        self.chat.as_ref().is_some_and(|c| {
            !c.waiting_for_codex
                && c.model.binding() == binding
                && binding != Some("")
                && (c.agent != "soul" || (binding.is_some() && c.model.connected()))
        })
    }

    fn chat_submit(
        &mut self,
        request: String,
        subscription: u64,
        binding: Option<String>,
        text: String,
        attachments: Vec<thinkterm_agent_chat::Attachment>,
    ) {
        if !self
            .chat
            .as_ref()
            .is_some_and(|chat| chat.subscription == Some(subscription))
        {
            self.publish_submission(&request, false);
            return;
        }
        if !self.chat_accepts(binding.as_deref()) || self.pending_submission.is_some() {
            self.publish_submission(&request, false);
            if let Some(chat) = self.chat.as_mut() {
                chat.model.draft_kept();
                self.publish_chat();
            }
            return;
        }
        let chat = self.chat.as_mut().expect("matching chat");
        let Some(text) = chat.model.prepare_send(text, &attachments) else {
            self.publish_submission(&request, false);
            self.publish_chat();
            return;
        };
        if matches!(chat.agent.as_str(), "codex" | "claude") {
            // Neither bridge emits Submission events. The core owns a row
            // once sent or held for this conversation, even during a redial.
            let accepted = self.chat_say(text, attachments);
            self.publish_submission(&request, accepted);
            self.publish_chat();
            return;
        }
        // Keep the editor's draft until the host confirms this exact request.
        let row = chat.model.sending(&text, &attachments);
        let op = ChatOp::Send { text, attachments, client_id: None, binding: None };
        if self.chat_op_with_request(op, Some(&request)) {
            self.pending_submission = Some(PendingSubmission { request, sent: Instant::now(), probed: false });
            self.chat.as_mut().unwrap().model.sent_as(row);
        } else {
            self.publish_submission(&request, false);
            self.chat_ended(false, "chat channel closed before sending");
        }
        self.publish_chat();
    }

    fn chat_cmd(&mut self, cmd: ChatCmd) {
        if matches!(cmd, ChatCmd::Open { .. } | ChatCmd::Close) { self.end_submission_unanswered(); }
        match cmd {
            ChatCmd::Open { pane, agent, subscription } => {
                {
                    self.check.reported.1 = false;
                    network::note(|s| {
                        s.chat_end(None);
                        s.chat_open(None);
                    });
                }
                self.views_dirty.set(true);
                if let Some(chat) = self.chat.take() {
                    self.keep_chat(chat);
                }
                self.chat_redial_reset();
                // One left a while ago shows what it held at once; with its
                // channel still open it is as it is now, else its bridge
                // sends it anew as a channel opens.
                let server = self.chat_server();
                match self.kept_chat(pane, &agent) {
                    Some((model, Some((generation, since)))) => {
                        self.chat = Some(ChatSession {
                            pane,
                            server,
                            agent,
                            generation,
                            since,
                            model,
                            subscription,
                            revision: 0,
                            touch_pending: true,
                            waiting_for_codex: false,
                        });
                        self.chat_send_held();
                    }
                    kept => {
                        let model = kept.map(|(model, _)| model).unwrap_or_else(|| ChatModel::new(pane, &agent));
                        self.chat = Some(ChatSession {
                            pane,
                            server,
                            agent,
                            generation: 0,
                            since: Instant::now(),
                            model,
                            subscription,
                            revision: 0,
                            touch_pending: true,
                            waiting_for_codex: false,
                        });
                        self.chat_connect();
                    }
                }
                self.probe_session();
            }
            ChatCmd::Snapshot(subscription) => {
                if !self.chat.as_ref().is_some_and(|chat| chat.subscription == Some(subscription)) {
                    return;
                }
            }
            ChatCmd::Close => {
                network::note(|s| s.chat_end(None));
                if let Some(app) = &self.app { app.set_chat_pane(None); }
                self.views_dirty.set(true);
                self.chat_owed = None;
                if let Some(chat) = self.chat.take() {
                    self.keep_chat(chat);
                }
                self.chat_redial_at = None;
                return;
            }
            ChatCmd::Send { text, attachments } => {
                if let Some(text) = self.chat.as_mut().and_then(|chat| chat.model.prepare_send(text, &attachments)) {
                    self.chat_say(text, attachments);
                }
            }
            ChatCmd::Resend(id) => {
                if let Some((text, attachments)) = self.chat.as_mut().and_then(|chat| chat.model.resend(&id)) {
                    self.chat_send_as(Some(id), text, attachments);
                }
            }
            ChatCmd::SetModel { model, effort } => {
                self.chat_op_or_end(ChatOp::SetModel { model, effort, binding: None });
            }
            ChatCmd::Answer { ask, choice, answers, selections } => {
                let choice = match choice.as_str() {
                    "accept" => ChatChoice::Accept,
                    "accept_for_session" => ChatChoice::AcceptForSession,
                    _ => ChatChoice::Decline,
                };
                if let Some(picker) = self.chat.as_ref().and_then(|chat| chat.model.codex_picker()) {
                    if ask != picker || choice != ChatChoice::Accept {
                        return;
                    }
                    let thread = match (selections.as_slice(), answers.as_slice()) {
                        ([], [one]) => one,
                        ([picks], _) if picks.len() == 1 => &picks[0],
                        _ => return,
                    };
                    self.chat_op_or_end(ChatOp::PickCodex { ask, thread: thread.clone() });
                } else {
                    self.chat_op_or_end(ChatOp::Answer { ask, choice, answers, selections });
                }
            }
            ChatCmd::Interrupt => {
                self.chat_op_or_end(ChatOp::Interrupt);
            }
            ChatCmd::Older => {
                let Some(chat) = self.chat.as_mut() else {
                    return;
                };
                if !chat.model.has_more() {
                    return;
                }
                chat.model.loading_older();
                if !self.chat_op(ChatOp::Older) {
                    if let Some(chat) = self.chat.as_mut() {
                        chat.model.older_failed();
                    }
                }
            }
            ChatCmd::Load => {
                if let Some(chat) = self.chat.as_mut() {
                    chat.model.reload_sent();
                }
                self.chat_op_or_end(ChatOp::Reload);
            }
            ChatCmd::Install => {
                self.chat_op(ChatOp::Install);
            }
            ChatCmd::Retry => {
                self.chat_redial_reset();
                self.chat_connect();
                self.probe_session();
            }
            ChatCmd::Toggle(row) => {
                if let Some(chat) = self.chat.as_mut() {
                    chat.model.toggle(&row);
                }
            }
            ChatCmd::OpenFile(path) => {
                self.chat_op(ChatOp::Open { path });
            }
        }
        self.publish_chat();
    }

    /// The daemon can outlive the Codex in the terminal. Invalidate the
    /// old channel immediately, even if it still sends replies.
    fn codex_presence(&mut self, present: bool) {
        let Some(chat) = self.chat.as_mut() else { return };
        if present {
            if !chat.waiting_for_codex { return; }
            chat.waiting_for_codex = false;
            // What was left unsent under no conversation when Codex went
            // (an older bridge names none) shows again, given up: one that
            // never names it would not bring it back.
            let left = (chat.server.clone(), chat.pane, chat.agent.clone(), None);
            if let Some(sends) = self.pending_sends.remove(&left) {
                sends.restore(&mut chat.model);
            }
            self.chat_redial_reset();
            self.chat_connect();
        } else {
            if chat.waiting_for_codex { return; }
            // Also with the channel retired already, as the bridge said its
            // conversation went: the redial on its way would find no Codex
            // in the pane, and the chat would not open again when one
            // starts there.
            chat.waiting_for_codex = true;
            if chat.generation != 0 {
                if let Some(link) = &self.link {
                    link.chat_close(chat.generation);
                }
                chat.generation = 0;
            }
            self.chat_redial_at = None;
            chat.leave_codex(&mut self.pending_sends);
            chat.model.apply(thinkterm_agent_chat::Ev::Error {
                need: Some(thinkterm_agent_chat::Need::CodexThread),
                message: "Codex left the pane".into(),
                can_load: false,
            });
        }
        self.publish_chat();
    }

    /// Open the chat's channel on the connection, for the chat on show:
    /// an opening of its own, which lines of any before do not count in.
    fn chat_connect(&mut self) {
        let back = self.coming_back();
        let server = self.attached_chat_server();
        if self.link.is_some() && server.is_none() {
            // The SSH transport can be up before the mux handshake identifies the server.
            if let Some(chat) = &mut self.chat { chat.model.lost(); }
            return;
        }
        if let Some(server) = server.as_deref() {
            if !self.bind_chat_server(server) { return; }
        }
        // A receipt on the previous channel cannot arrive on its replacement.
        self.end_submission_unanswered();
        let Some(chat) = self.chat.as_mut() else {
            return;
        };
        // The channel of the opening before, if it is open still (a tap
        // on Try again while it hangs), goes.
        if chat.generation != 0 {
            if let Some(link) = &self.link {
                link.chat_close(chat.generation);
            }
        }
        self.chat_openings += 1;
        chat.generation = self.chat_openings;
        chat.since = Instant::now();
        {
            self.check.reported.1 = false;
            network::note(|s| s.chat_open(Some(chat.generation)));
        }
        chat.model.reconnecting();
        let opened = self.link.as_ref().is_some_and(|link| link.chat_open(chat.pane, chat.generation));
        if !opened {
            // The next successful mux handshake opens it again.
            if back {
                chat.model.lost();
            } else {
                chat.model.ended(false, "not connected");
            }
        }
    }

    /// Pane numbers belong to one running mux. An SSH address can be edited or its mux restarted.
    fn bind_chat_server(&mut self, server: &str) -> bool {
        let Some(chat) = &mut self.chat else { return false };
        if chat.server.as_deref().is_some_and(|prior| prior != server) {
            let subscription = chat.subscription;
            self.chat_cmd(ChatCmd::Close);
            if let Some(subscription) = subscription {
                self.notify.on_published("chat_closed".into(), subscription.to_string());
            }
            return false;
        }
        if chat.server.is_none() { chat.server = Some(server.to_owned()); }
        true
    }

    fn resume_chat(&mut self) {
        if self.chat.is_some() {
            self.chat_redial_at = None;
            self.chat_connect();
            self.publish_chat();
        }
    }

    /// Whether a connection that is down comes back by itself, where the
    /// person lets it: the App's own redial, a dial made again after a
    /// wait, or one on its way.
    fn coming_back(&self) -> bool {
        self.auto_reconnect()
            && (self.app.is_some() || self.redial_at.is_some() || matches!(self.conn, Conn::Connecting | Conn::Attaching))
    }

    /// The chat's channel ended by itself (`missing`: the host's ThinkTerm
    /// has no bridge). It is opened again after a wait, said as
    /// reconnecting meanwhile -- unless its bridge said what is wrong,
    /// which a new channel would only say again, or it was tried enough.
    fn chat_ended(&mut self, missing: bool, reason: &str) {
        network::note(|s| s.chat_end(Some(reason)));
        self.end_submission_unanswered();
        let Some(chat) = self.chat.as_mut() else {
            return;
        };
        if chat.since.elapsed() >= CHAT_STEADY {
            self.chat_redial_wait = CHAT_REDIAL_FIRST;
            self.chat_redial_tries = 0;
        }
        if missing || chat.model.has_problem() || self.chat_redial_tries >= CHAT_REDIAL_TRIES {
            chat.model.ended(missing, reason);
            self.chat_redial_at = None;
            return;
        }
        chat.model.lost();
        self.chat_redial_tries += 1;
        self.chat_redial_at = Some(Instant::now() + self.chat_redial_wait);
        self.notify
            .on_log(format!("chat: opening again in {} s: {reason}", self.chat_redial_wait.as_secs()));
        self.chat_redial_wait = (self.chat_redial_wait * 2).min(CHAT_REDIAL_MOST);
    }

    /// The connection the chat's channel went over went: said as
    /// reconnecting while the connection comes back by itself; the chat
    /// opens after the mux handshake confirms its server.
    fn chat_cut(&mut self, reason: &str) {
        network::note(|s| s.chat_end(Some(reason)));
        self.end_submission_unanswered();
        self.chat_redial_at = None;
        self.forget_kept_channels();
        let back = self.auto_reconnect() && !self.redial_lasting;
        if let Some(chat) = self.chat.as_mut() {
            if back && !chat.model.has_problem() {
                chat.model.lost();
            } else {
                chat.model.ended(false, reason);
            }
        }
    }

    /// The connection is not coming back by itself after all (the dial
    /// failed for good, or was tried enough): a chat said as reconnecting
    /// says it was cut off, and a tap tries again.
    fn chat_off(&mut self, reason: &str) {
        network::note(|s| s.chat_end(Some(reason)));
        self.end_submission_unanswered();
        self.chat_redial_at = None;
        self.forget_kept_channels();
        if let Some(chat) = self.chat.as_mut() {
            chat.model.ended(false, reason);
            self.publish_chat();
        }
    }

    /// The chat's channel opened again once its wait is over: on the
    /// connection if it is up, else with its return.
    fn chat_redial_if_due(&mut self) {
        if self.chat_redial_at.is_none_or(|at| Instant::now() < at) {
            return;
        }
        self.chat_redial_at = None;
        if self.chat.is_none() {
            return;
        }
        self.chat_connect();
        self.probe_session();
        self.publish_chat();
    }

    /// The waits start over: a chat opened anew, or a tap.
    fn chat_redial_reset(&mut self) {
        self.chat_redial_at = None;
        self.chat_redial_wait = CHAT_REDIAL_FIRST;
        self.chat_redial_tries = 0;
    }

    /// The server the chats are of: the App's, or with it gone (the
    /// connection down) the one last heard from.
    fn chat_server(&self) -> Option<String> {
        self.attached_chat_server().or_else(|| self.agents_server.clone())
    }

    fn attached_chat_server(&self) -> Option<String> {
        if self.app.as_ref().is_some_and(|app| !app.connected())
            || (self.app.is_none() && matches!(self.conn, Conn::Connecting | Conn::Attaching)) {
            return None;
        }
        self.link.as_ref().filter(|link| link.is_open())?.lease().server_id.clone()
    }

    /// Keep a chat left, for a while, in place of one kept for its pane --
    /// its channel open too while the agent was connected to: opened again,
    /// it is there at once. One still connecting is not kept going: a load
    /// the bridge would make by itself is for a chat on show only.
    fn keep_chat(&mut self, mut chat: ChatSession) {
        // These panes can switch conversations while the chat is closed.
        // Revalidate the binding before publishing any rows on the next open.
        if matches!(chat.agent.as_str(), "soul" | "codex") {
            if chat.generation != 0 {
                if let Some(link) = &self.link {
                    link.chat_close(chat.generation);
                }
            }
            if chat.agent == "codex" {
                chat.leave_codex(&mut self.pending_sends);
            }
            return;
        }
        let now = Instant::now();
        let live = chat.generation != 0 && chat.model.connected() && self.link.is_some();
        if !live && chat.generation != 0 {
            if let Some(link) = &self.link {
                link.chat_close(chat.generation);
            }
        }
        let gone: Vec<KeptChat> = self
            .chats_kept
            .extract_if(.., |kept| now.duration_since(kept.left) >= CHAT_KEPT_FOR || kept.pane == chat.pane)
            .collect();
        for kept in gone {
            self.evict_chat(kept);
        }
        self.chats_kept.push(KeptChat {
            pane: chat.pane,
            agent: chat.agent,
            server: chat.server.or_else(|| self.chat_server()),
            left: now,
            model: chat.model,
            channel: live.then_some((chat.generation, chat.since)),
        });
        if self.chats_kept.len() > CHATS_KEPT {
            let oldest = self.chats_kept.remove(0);
            self.evict_chat(oldest);
        }
        self.limit_idle_chats(false);
    }

    fn limit_idle_chats(&mut self, opening_file: bool) {
        // The cached conversations themselves stay available.
        let limit = CHANNELS_KEPT.saturating_sub(self.files.channels(opening_file));
        while self.chats_kept.iter().filter(|kept| kept.channel.is_some()).count() > limit {
            if let Some(kept) = self.chats_kept.iter_mut().find(|kept| kept.channel.is_some()) {
                if let (Some((generation, _)), Some(link)) = (kept.channel.take(), &self.link) {
                    link.chat_close(generation);
                }
            }
        }
    }

    fn evict_chat(&mut self, kept: KeptChat) {
        if let (Some((generation, _)), Some(link)) = (kept.channel, &self.link) {
            link.chat_close(generation);
        }
        // Claude restores the local outbox by pane. The next ClaudeState
        // checks its saved binding before any held message can leave.
        let binding = kept.model.binding().filter(|_| kept.agent != "claude").map(str::to_owned);
        if let Some(pending) = kept.model.into_pending_sends() {
            self.pending_sends.insert((kept.server, kept.pane, kept.agent, binding), pending);
        }
    }

    /// The chat of `pane` and `agent` on this server, kept since it was
    /// left, if not too long ago; and its channel, if it is still open.
    fn kept_chat(&mut self, pane: u32, agent: &str) -> Option<(ChatModel, Option<(u64, Instant)>)> {
        self.expire_kept_chats();
        let server = self.chat_server();
        if let Some(at) = self
            .chats_kept
            .iter()
            .position(|kept| kept.pane == pane && kept.agent == agent && kept.server == server)
        {
            let mut kept = self.chats_kept.remove(at);
            kept.model.shown_again();
            return Some((kept.model, kept.channel));
        }
        self.pending_sends.remove(&(server, pane, agent.to_string(), None))
            .map(|pending| (pending.into_chat(pane), None))
    }

    /// Kept chats left too long ago go, and the channels of ones left a
    /// while ago close.
    fn expire_kept_chats(&mut self) {
        let now = Instant::now();
        let gone: Vec<KeptChat> = self
            .chats_kept
            .extract_if(.., |kept| now.duration_since(kept.left) >= CHAT_KEPT_FOR)
            .collect();
        for kept in gone {
            self.evict_chat(kept);
        }
        for kept in &mut self.chats_kept {
            if kept.channel.is_some() && now.duration_since(kept.left) >= CHANNEL_KEPT_FOR {
                if let (Some((generation, _)), Some(link)) = (kept.channel.take(), &self.link) {
                    link.chat_close(generation);
                }
            }
        }
    }

    /// The connection the kept chats' channels went over went: none of
    /// them is open any more.
    fn forget_kept_channels(&mut self) {
        for kept in &mut self.chats_kept {
            kept.channel = None;
        }
    }

    /// A tap on a thread or chat should not wait for transport keepalives
    /// to discover a dead path. Only mux answers can confirm readiness.
    fn probe_session(&self) {
        if let Some(link) = &self.link {
            link.probe();
        }
    }

    /// `op` for the chat's bridge; one that cannot go out leaves the chat
    /// saying it is cut off, not seeming to have taken it.
    fn chat_op_or_end(&mut self, op: ChatOp) {
        if !self.chat_op(op) {
            if let Some(chat) = self.chat.as_mut() {
                chat.model.ended(false, "not connected");
            }
        }
    }

    /// Whether `op` went out to the chat's bridge.
    fn chat_op(&mut self, op: ChatOp) -> bool {
        self.chat_op_with_request(op, None)
    }

    fn chat_op_with_request(&mut self, op: ChatOp, request: Option<&str>) -> bool {
        let Some(chat) = self.chat.as_mut() else {
            return false;
        };
        // chat_accepts already compared the native snapshot with this exact
        // binding. The remote bridge must still check it after SSH transit.
        let encoded = if let Some(id) = chat.model.binding() {
            serde_json::to_value(&op).and_then(|mut v| {
                v["binding"] = serde_json::json!(id);
                if let Some(request) = request { v["request"] = serde_json::json!(request); }
                serde_json::to_string(&v)
            })
        } else {
            serde_json::to_string(&op)
        };
        let sent = match (&self.link, encoded) {
            (Some(link), Ok(line)) => link.chat_send(chat.generation, line),
            _ => false,
        };
        if sent {
            // A refusal that comes next is of this, not of words said.
            chat.model.sent_as(None);
        }
        sent
    }

    /// Words for the agent, and the files with them: on show at once as
    /// sending, and sent now while the chat is connected -- else held, to
    /// go once it is (`chat_send_held`). A command, which shows no row, is
    /// put back in the field while it is not.
    fn chat_say(
        &mut self,
        text: String,
        attachments: Vec<thinkterm_agent_chat::Attachment>,
    ) -> bool {
        let Some(chat) = self.chat.as_mut() else {
            return false;
        };
        let connected = chat.model.connected();
        match chat.model.sending(&text, &attachments) {
            Some(_) if !connected => true,
            None if !connected => {
                chat.model.command_not_sent(&text);
                false
            }
            id => self.chat_send_as(id, text, attachments),
        }
    }

    /// Send what was said as `id` (none for a command). Words that cannot
    /// go out now are held, to go once the chat is connected again: the
    /// connection's going says the chat is cut off. A command is put back
    /// in the field.
    fn chat_send_as(
        &mut self,
        id: Option<String>,
        text: String,
        attachments: Vec<thinkterm_agent_chat::Attachment>,
    ) -> bool {
        let client_id = id.clone().filter(|_| self.chat.as_ref().is_some_and(|chat| chat.agent == "claude"));
        let sent = self.chat_op(ChatOp::Send {
            text: text.clone(),
            attachments,
            client_id,
            binding: None,
        });
        let Some(chat) = self.chat.as_mut() else {
            return false;
        };
        match (sent, id) {
            (true, id) => chat.model.sent_as(id),
            (false, Some(id)) => chat.model.hold(&id),
            (false, None) => {
                chat.model.command_not_sent(&text);
                return false;
            }
        }
        true
    }

    /// What was said while the chat was not connected, sent now that it is.
    fn chat_send_held(&mut self) {
        let held = match self.chat.as_mut() {
            Some(chat) => chat.model.take_held(),
            None => return,
        };
        let several = held.len() > 1;
        for (id, text, attachments) in held {
            self.chat_send_as(Some(id), text, attachments);
        }
        // A refusal that comes now cannot be told to be of which.
        if several {
            if let Some(chat) = self.chat.as_mut() {
                chat.model.sent_as(None);
            }
        }
    }

    /// The chat on show, as the shell draws it: its new small pictures
    /// first ("chat_picture", each once, by the key its rows name them
    /// by), a file it asked to see ("chat_file", once), then the view.
    fn publish_chat(&mut self) {
        self.publish_chat_change(ViewChange::Snapshot);
    }

    fn publish_chat_change(&mut self, change: ViewChange) {
        self.chat_owed = None;
        self.chat_made = Instant::now();
        if let (Some(app), Some(chat)) = (&self.app, &self.chat) {
            app.set_chat_pane(Some((chat.pane as usize, chat.model.history_ready())));
        }
        self.touch_loaded_chat();
        if let Some(chat) = self.chat.as_mut() {
            chat.revision += 1;
            if let (Some(subscription), ViewChange::LastReply) = (chat.subscription, change) {
                if let Some(value) = chat.model.last_reply_update() {
                    let update = ChatPublication { subscription, revision: chat.revision, value };
                    self.notify.on_published("chat_reply".into(), json(&update));
                    return;
                }
            }
            for (key, data) in chat.model.new_pictures() {
                let picture = serde_json::json!({ "pane": chat.pane, "key": key, "data": data });
                self.notify.on_published("chat_picture".into(), picture.to_string());
            }
            for file in chat.model.take_files() {
                let shown = serde_json::json!({ "pane": chat.pane, "binding": chat.model.binding(), "file": file });
                self.notify.on_published("chat_file".into(), shown.to_string());
            }
            let view = chat.model.view();
            if let Some(subscription) = chat.subscription {
                let snapshot = ChatPublication { subscription, revision: chat.revision, value: view };
                self.notify.on_published("chat_snapshot".into(), json(&snapshot));
            } else {
                self.notify.on_published("chat".into(), json(&view));
            }
        }
    }

    /// The chat as its bridge left it, once its time has come.
    fn publish_chat_owed(&mut self) {
        if let Some(change) = self.chat_owed {
            if self.chat_made.elapsed() >= CHAT_EVERY {
                self.publish_chat_change(change);
            }
        }
    }

    fn touch_loaded_chat(&mut self) {
        if let (Some(app), Some(chat)) = (&self.app, &mut self.chat) {
            if chat.touch_pending && chat.model.history_ready() && self.platform.shown() {
                chat.touch_pending = !app.touch_loaded_chat(chat.pane as usize);
            }
        }
    }

    fn view_set(&self) -> ViewSet {
        ViewSet {
            revision: 0,
            connection: 0, // filled in beside the revision at publication
            tabs: self.view("tabs"),
            threads: self.view("threads"),
            tree: self.view("tree"),
            sidebar: self.view("sidebar"),
            navs: self.view("navs"),
            panes: self.view("panes"),
            agents: self.view("agents"),
            status: self.view("status"),
            layout: self.view("layout"),
        }
    }

    /// The focused pane's visible rows (`App::screen_text`) as JSON.
    fn screen_json(&self) -> String {
        self.app
            .as_ref()
            .and_then(|app| app.screen_text())
            .map(|t| json(&t))
            .unwrap_or_else(|| "null".into())
    }

    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Attach {
                layer,
                width,
                height,
                scale,
                reply,
            } => {
                let generation = match self.attach(layer, width, height, scale) {
                    Ok(generation) => generation,
                    Err(err) => {
                        self.fail(format!("attach: {err:#}"));
                        0
                    }
                };
                let _ = reply.send(generation);
            }
            Cmd::Resize {
                generation,
                width,
                height,
                scale,
            } => self.resize(generation, width, height, scale),
            Cmd::Detach { generation, reply } => {
                self.detach(generation);
                let _ = reply.send(());
            }
            Cmd::Render => self.render(),
            Cmd::SetTerminalCovered(covered) => {
                self.terminal_covered = covered;
                if let Some(app) = &self.app {
                    if !covered && self.platform.shown() && self.target.is_some() {
                        app.fit_mobile_atlases(true, MOBILE_ATLAS_SIDE);
                        self.gpu_poll_at = None;
                    }
                    app.set_terminal_covered(covered);
                } else if !covered {
                    self.request_frame();
                }
            }
            Cmd::Animate(on) => {
                self.animating = on;
                if on {
                    self.request_frame();
                }
            }
            Cmd::Stats { reply } => {
                let _ = reply.send(self.stats_json());
            }
            Cmd::Shutdown => {}
            Cmd::Connect { params, painter } => {
                crate::security_key::ask_again();
                if let Err(err) = self.connect(params, painter) {
                    self.fail(format!("connect: {err:#}"));
                    self.conn = Conn::Disconnected(format!("{err:#}"));
                    self.set_status(&format!("failed: {err:#}"));
                    self.chat_off(&format!("{err:#}"));
                }
            }
            Cmd::Disconnect => {
                self.cancel_preparations();
                self.disconnect();
                self.set_status("disconnected");
                // Asked for (not a redial, which `connect` makes): no word
                // will come of the agents now, so none is left waiting. The
                // next connection tells them again, as told already -- those
                // of a let-go before it too, if it never got to tell them.
                let mut waited = std::mem::take(&mut self.agents_waited);
                waited.extend(self.agents_waiting.iter().map(|(pane, told)| (*pane, told.clone())));
                self.forget_agents();
                self.agents_waited = waited;
            }
            Cmd::Net { serial, dial, net } => self.on_net(serial, dial, net),
            Cmd::Dialed { serial, outcome } => self.on_dialed(serial, outcome),
            Cmd::Attached { serial, outcome } => self.on_attached(serial, outcome),
            Cmd::Key {
                name,
                ctrl,
                alt,
                shift,
            } => {
                let Some(app) = self.app.clone() else {
                    return;
                };
                let dom = DomKey {
                    key: &name,
                    code: "",
                    ctrl,
                    alt,
                    shift,
                    meta: false,
                    composing: false,
                };
                match map_key(&dom) {
                    Some((key, mods)) => {
                        self.stats.inputs_sent += 1;
                        app.key_down(key, mods, shift);
                    }
                    None => self.notify.on_log(format!("key {name:?} has no mapping")),
                }
            }
            Cmd::Text(text) => {
                if let Some(app) = &self.app {
                    if !text.is_empty() {
                        self.stats.inputs_sent += 1;
                        app.text(&text);
                    }
                }
            }
            Cmd::Paste(text) => {
                if let Some(app) = &self.app {
                    self.stats.inputs_sent += 1;
                    app.paste(&text);
                }
            }
            Cmd::Scroll(lines) => {
                if let Some(app) = self.app.clone() {
                    let vp = self.platform.viewport();
                    app.wheel(&WheelInput {
                        x: vp.width / 2.0,
                        y: vp.height / 2.0,
                        // The shell counts lines back into history; the
                        // App counts down the page.
                        delta: WheelDelta::Lines(-(lines as f64)),
                        mods: KeyModifiers::NONE,
                        ctrl: false,
                        trusted: true,
                    });
                }
            }
            Cmd::Composing(on) => {
                self.composing = on;
                if let Some(app) = &self.app {
                    app.composing(on);
                }
            }
            Cmd::View { name, reply } => {
                let _ = reply.send(self.view(&name));
            }
            Cmd::UploadFor(id) => {
                if let Some(app) = &self.app {
                    self.upload_panes.insert(id, (app.focused_pane(), app.server_id()));
                }
                if let Some(owner) = self.upload_owner() {
                    let start = UploadStart { owner, connection: self.upload_connection() };
                    self.upload_hosts.insert(id, start);
                }
            }
            Cmd::Upload { id, name, path, draft } => {
                // The pane focused as it was begun; one begun with no App
                // yet, the one focused now.
                if let Some(app) = &self.app {
                    self.upload_panes.entry(id).or_insert_with(|| (app.focused_pane(), app.server_id()));
                }
                let owner = self.upload_hosts.remove(&id).map(|start| start.owner);
                if owner.is_none() || owner != self.upload_owner() {
                    self.upload_ended(id, Err("the host changed".into()));
                } else {
                    match self.link.as_ref().and_then(|link| link.upload(id, name, path, draft)) {
                        Some(dial) => {
                            self.upload_dials.insert(id, dial);
                            if draft {
                                self.draft_uploads.insert(id, DraftUpload::Uploading {
                                    owner, discard: false, sent_all: false,
                                });
                            }
                        }
                        None => self.upload_ended(id, Err("not connected".into())),
                    }
                }
            }
            Cmd::UploadTo { id, name, path, folder, connection } => {
                self.upload_panes.remove(&id);
                // The picker can outlive the listing's connection. UploadFor
                // only runs once it returns, before the local file is copied.
                let same = self.upload_hosts.remove(&id).is_some_and(|begun| {
                    Some(begun.owner) == self.upload_owner()
                        && begun.connection.as_ref() == Some(&connection)
                        && begun.connection == self.upload_connection()
                });
                if !same {
                    self.upload_ended(id, Err("connection_changed".into()));
                    return;
                }
                match self.link.as_ref().and_then(|link| link.upload_to(id, name, path, folder)) {
                    Some(dial) => {
                        self.upload_dials.insert(id, dial);
                    }
                    None => self.upload_ended(id, Err("not connected".into())),
                }
            }
            Cmd::PasteUpload { id, text } => {
                // Not on a server started anew since, or another -- the App
                // may have reconnected to one by itself meanwhile: its pane
                // ids are other terminals'. The upload says where the file
                // went all the same.
                if let (Some((pane, server)), Some(app)) = (self.upload_panes.remove(&id), &self.app) {
                    if server.is_some() && server == app.server_id() {
                        self.stats.inputs_sent += 1;
                        app.paste_into(pane, &text);
                    }
                }
            }
            // Forgotten for the dials made again by itself too: they ask
            // for the key the host has now. What the host's server said for
            // QUIC under the old key goes with it.
            Cmd::ForgetHostKey => {
                self.forget_file_destinations();
                if let Some(ssh) = self.ssh.as_ref() {
                    crate::quic::forget(ssh);
                } else if let Some((host, port, user)) = &self.last_host {
                    // Disconnect drops credentials, but keeps this endpoint.
                    crate::quic::forget_endpoint(host, *port, user);
                }
                if let Some(link) = &self.link {
                    link.forget_host_key();
                }
                if let Some(ssh) = self.ssh.as_mut() {
                    ssh.known_host = None;
                }
            }
            Cmd::ForgetJumpHostKey => {
                self.forget_file_destinations();
                if let Some(link) = &self.link {
                    link.forget_jump_host_key();
                }
                if let Some(jump) = self.ssh.as_mut().and_then(|ssh| ssh.jump.as_mut()) {
                    jump.known_host = None;
                }
            }
            Cmd::MonitorStart(interval) => {
                let link = self.link.clone();
                self.monitor.start(interval, link.as_ref(), &*self.notify);
                self.observation_changed();
            }
            Cmd::MonitorLeave => {
                self.monitor.leave(self.link.as_ref());
                self.observation_changed();
            }
            Cmd::MonitorStop => {
                self.monitor.stop(self.link.as_ref());
                self.observation_changed();
            }
            Cmd::MonitorProcesses { on, query } => {
                let link = self.link.clone();
                self.monitor.processes(on, &query, link.as_ref(), &*self.notify);
            }
            Cmd::FilesOpen(request) => {
                let folders = self.files.opens(self.terminals_folder());
                self.ask_files(Ask::List { request, folders });
            }
            Cmd::FilesList { request, path } if path.is_empty() => {
                self.ask_terminal_folder(request, self.app.as_ref().map(|app| app.focused_pane()));
            }
            Cmd::FilesList { request, path } => {
                self.ask_files(Ask::List { request, folders: vec![path] });
            }
            Cmd::Files(ask) => self.ask_files(ask),
            Cmd::CheckConnection => {
                // A dial that failed is made again now, its waits forgiven:
                // the phone came back to the app, or to a network.
                crate::security_key::ask_again();
                if self.redialing && !self.redial_lasting && self.app.is_none() && matches!(self.conn, Conn::Disconnected(_)) {
                    self.redial_tries = 0;
                    self.redial_wait = REDIAL_FIRST;
                    self.redial_at = Some(Instant::now());
                }
                if let Some(link) = &self.link {
                    link.recheck_terminal();
                    link.probe();
                }
                if let Some(app) = self.app.clone() {
                    app.reconnect_now();
                }
            }
            Cmd::FinishChatUpload { id, discard } => self.finish_chat_upload(id, discard),
            Cmd::UploadUnpasted(id) => {
                self.upload_panes.remove(&id);
            }
            Cmd::CancelUpload(id) => {
                // Its pane too, for one begun whose file never came.
                self.upload_panes.remove(&id);
                self.upload_hosts.remove(&id);
                if self.draft_uploads.contains_key(&id) {
                    // The app can still see an unfinished attachment after
                    // its receipt arrived, until its next status poll.
                    self.finish_chat_upload(id, true);
                } else if let Some(link) = &self.link {
                    link.cancel_upload(id);
                }
            }
            Cmd::ChromeClick { action, pane, tab } => {
                if let Some(app) = self.app.clone() {
                    let click = thinkterm_web::commands::chrome_click(
                        &action,
                        pane.map(|p| p as usize),
                        tab.map(|t| t as usize),
                    );
                    match click {
                        Some(click) => app.on_chrome_click(click),
                        None => self
                            .notify
                            .on_log(format!("chrome click {action:?} is not a thing")),
                    }
                }
            }
            Cmd::SideClick { kind, id, flag } => {
                if let Some(app) = self.app.clone() {
                    if kind == "thread" {
                        self.probe_session();
                    }
                    match thinkterm_web::commands::side_click(&kind, id, flag) {
                        Some(click) => app.on_side_click(click),
                        None => self
                            .notify
                            .on_log(format!("side click {kind:?} is not a thing")),
                    }
                }
            }
            Cmd::SideKey { key, value } => {
                if let Some(app) = self.app.clone() {
                    app.on_side_key(&key, value);
                }
            }
            Cmd::ContextMenu { kind, id, reply } => {
                let json = self
                    .app
                    .as_ref()
                    .map(|app| json(&app.context_menu(&kind, &id)))
                    .unwrap_or_else(|| "[]".into());
                let _ = reply.send(json);
            }
            Cmd::MenuAction { id, reply } => {
                let json = self
                    .app
                    .clone()
                    .map(|app| json(&app.menu_action(&id)))
                    .unwrap_or_else(|| "{\"handled\":false,\"copy\":null,\"paste\":false}".into());
                let _ = reply.send(json);
            }
            Cmd::SetSpace(id) => {
                if let Some(app) = &self.app {
                    app.set_space(&id);
                }
            }
            Cmd::MoveRow { kind, id, before } => {
                if let Some(app) = self.app.clone() {
                    let moved = match kind.as_str() {
                        "thread" => app.move_thread(&id, before.as_deref()),
                        "project" => app.move_project(&id, before.as_deref()),
                        _ => false,
                    };
                    if !moved {
                        self.notify
                            .on_log(format!("move {kind} {id:?} before {before:?} refused"));
                    }
                }
            }
            Cmd::TakeOver => {
                if let Some(app) = self.app.clone() {
                    app.take_over();
                }
            }
            Cmd::Chat(cmd) => self.chat_cmd(cmd),
            Cmd::ChatSubmit { request, subscription, binding, text, attachments } => self.chat_submit(request, subscription, binding, text, attachments),
            Cmd::ChatAction(binding, cmd) => {
                if self.chat_accepts(binding.as_deref()) {
                    self.chat_cmd(cmd);
                }
            }
            Cmd::AgentToggleSubtasks(pane) => {
                if let Some(app) = &self.app {
                    app.agent_toggle_subtasks(pane as usize);
                    // The App tells of no change for a fold, as the page
                    // redraws the panel itself: the views are made again.
                    self.views_dirty.set(true);
                }
            }
            Cmd::Pointer { kind, x, y } => {
                if let Some(app) = self.app.clone() {
                    let what = match kind.as_str() {
                        "down" => thinkterm_web::app::Pointer::Down,
                        "move" => thinkterm_web::app::Pointer::Move,
                        _ => thinkterm_web::app::Pointer::Up,
                    };
                    app.pointer(
                        &PointerInput {
                            x,
                            y,
                            button: 0,
                            buttons_down: what != thinkterm_web::app::Pointer::Up,
                            mods: KeyModifiers::NONE,
                        },
                        what,
                    );
                }
            }
            Cmd::Mouse { kind, x, y, button, held, mods } => {
                if let Some(app) = self.app.clone() {
                    let what = match kind.as_str() {
                        "down" => thinkterm_web::app::Pointer::Down,
                        "move" => thinkterm_web::app::Pointer::Move,
                        _ => thinkterm_web::app::Pointer::Up,
                    };
                    app.pointer(&PointerInput { x, y, button, buttons_down: held, mods }, what);
                }
            }
            Cmd::Wheel { x, y, lines } => {
                if let Some(app) = self.app.clone() {
                    app.wheel(&WheelInput {
                        x,
                        y,
                        delta: WheelDelta::Lines(-lines),
                        mods: KeyModifiers::NONE,
                        ctrl: false,
                        trusted: true,
                    });
                }
            }
            Cmd::WheelPx { x, y, px } => {
                if let Some(app) = self.app.clone() {
                    app.wheel(&WheelInput {
                        x,
                        y,
                        delta: WheelDelta::Pixels(px),
                        mods: KeyModifiers::NONE,
                        ctrl: false,
                        trusted: true,
                    });
                }
            }
            Cmd::ScreenText { reply } => {
                let _ = reply.send(self.screen_json());
            }
            Cmd::MouseGrabbedAt { x, y, reply } => {
                let _ = reply.send(self.app.as_ref().is_some_and(|app| app.mouse_grabbed_at(x, y)));
            }
            Cmd::LinkAt { x, y, tap, reply } => {
                let _ = reply.send(self.app.as_ref().and_then(|app| app.link_at(x, y, tap)));
            }
            Cmd::Search { text, case_sensitive } => {
                if let Some(app) = self.app.clone() {
                    app.search(&text, case_sensitive);
                }
                self.search_wanted = (!text.is_empty()).then_some((text, case_sensitive));
            }
            Cmd::SearchStep { older } => {
                if let Some(app) = self.app.clone() {
                    app.search_step(older);
                }
            }
            Cmd::InstallStart { update, version } => self.install_start(update, version),
            Cmd::InstallReply(reply) => {
                if let Some(replies) = self.install.as_ref().and_then(|install| install.replies.as_ref()) {
                    let _ = replies.send(reply);
                }
            }
            Cmd::InstallClose => self.install_close(),
            Cmd::InstallEvent { id, event } => self.install_event(id, event),
            Cmd::TextBetween { anchor, head, reply } => {
                let _ = reply.send(self.app.as_ref().and_then(|app| app.text_between(anchor, head)));
            }
            Cmd::SetSelection { anchor, head } => {
                if let Some(app) = self.app.clone() {
                    app.set_selection(anchor, head);
                }
            }
            Cmd::ClearSelection => {
                if let Some(app) = self.app.clone() {
                    app.clear_selection();
                }
            }
            Cmd::Preview { pane, rows } => {
                if let Some(app) = self.app.clone() {
                    let notify = Arc::clone(&self.notify);
                    let task = app.preview_lines(pane, rows);
                    let _ = self.pool.spawner().spawn_local(async move {
                        match task.await {
                            Ok(rows) => notify.on_preview(pane as u32, json(&rows)),
                            Err(err) => notify.on_log(format!("preview of pane {pane}: {err:#}")),
                        }
                    });
                }
            }
            Cmd::ScreenPreview { pane } => {
                if let Some(app) = self.app.clone() {
                    let notify = Arc::clone(&self.notify);
                    let task = app.preview_tab(pane);
                    let _ = self.pool.spawner().spawn_local(async move {
                        match task.await {
                            Ok(screen) => notify.on_preview(pane as u32, json(&screen)),
                            Err(err) => notify.on_log(format!("tab of pane {pane}: {err:#}")),
                        }
                    });
                }
            }
            Cmd::SelectedText { reply } => {
                let _ = reply.send(self.app.as_ref().and_then(|app| app.selected_text()));
            }
            Cmd::FocusedPane { reply } => {
                let _ = reply.send(self.app.as_ref().map(|app| app.focused_pane() as u32));
            }
            Cmd::StepFont(by) => {
                if let Some(app) = self.app.clone() {
                    app.step_font(by);
                }
            }
            Cmd::SetSetting { key, value } => {
                self.settings.retain(|(k, _)| k != &key);
                self.settings.push((key.clone(), value.clone()));
                // The core's own: the connection up now stays as it is, and
                // its next dials follow the setting. The App has no such
                // setting.
                if CORE_SETTINGS.contains(&key.as_str()) {
                    let (quic, quic_tailnet) = (self.quic_allowed(), self.quic_tailnet_allowed());
                    if let Some(link) = &self.link {
                        link.set_quic(quic, quic_tailnet);
                    }
                    if let Some(ssh) = self.ssh.as_mut() {
                        ssh.quic = quic;
                        ssh.quic_tailnet = quic_tailnet;
                    }
                    return;
                }
                // A dial waiting to be made again follows the setting.
                if key == "auto-reconnect" && self.app.is_none() && self.ssh.is_some() {
                    self.redialing = self.auto_reconnect();
                    if !self.redialing {
                        // A wait shown as "connecting" is a failure now.
                        if self.redial_at.take().is_some() {
                            if let Conn::Disconnected(reason) = &self.conn {
                                let status = format!("failed: {reason}");
                                self.set_status(&status);
                            }
                        }
                    } else if !self.redial_lasting && matches!(self.conn, Conn::Disconnected(_)) {
                        // Back on: what failed is made again now, as the
                        // App does for a connection it had.
                        self.redial_tries = 0;
                        self.redial_wait = REDIAL_FIRST;
                        self.redial_at = Some(Instant::now());
                    }
                }
                // Turned off, a connection that is down no longer comes back
                // by itself: a chat waiting on it says it was cut off.
                if key == "auto-reconnect" && !self.auto_reconnect() && self.chat.as_ref().is_some_and(|chat| chat.model.reconnects()) {
                    let down = self.app.as_ref().is_none_or(|app| !app.connected()) || self.link.is_none();
                    if down {
                        self.chat_off("disconnected");
                    }
                }
                if let Some(app) = self.app.clone() {
                    if let Err(err) = app.set_setting(&key, &value) {
                        self.notify.on_log(format!("setting {key}: {err}"));
                    }
                    if key == "language" && self.chat.as_ref().is_some_and(|chat| chat.subscription.is_some()) {
                        self.publish_chat();
                    }
                    if key == "terminal-scheme" && !self.palette_tellable() {
                        self.palette_untold = true;
                    }
                }
            }
            Cmd::SetPalette(scheme) => {
                self.palette = scheme.clone();
                if let Some(app) = self.app.clone() {
                    Self::apply_palette(&app, &self.notify, scheme.as_deref());
                    if !self.palette_tellable() {
                        self.palette_untold = true;
                    }
                }
            }
            Cmd::SetFallbackPalette { scheme, unchosen } => {
                self.fallback = scheme;
                self.unchosen = unchosen;
                if let Some(app) = self.app.clone() {
                    self.apply_fallback(&app);
                    if !self.palette_tellable() {
                        self.palette_untold = true;
                    }
                }
            }
            Cmd::SetShown(shown) => {
                if !self.platform.set_shown(shown) {
                    return;
                }
                self.notify.on_log(format!("shown: {shown}"));
                self.observation_changed();
                if let Some(app) = self.app.clone() {
                    // As the browser does for a page or a machine coming on
                    // show: what it shows is looked at, sized and listed
                    // again, so a tab it shows is claimed now.
                    app.visibility_changed(shown);
                    if shown {
                        if self.target.is_some() && !self.terminal_covered {
                            app.fit_mobile_atlases(true, MOBILE_ATLAS_SIDE);
                            self.gpu_poll_at = None;
                        }
                        app.resize();
                        self.refresh_layout();
                        self.tell_palette(&app);
                    } else {
                        // A tab zoomed for want of room goes back to its
                        // split while nobody looks at it here.
                        app.leave_one_pane();
                    }
                }
            }
            Cmd::OnePane(one) => {
                if self.platform.set_one_pane(one) {
                    if let Some(app) = self.app.clone() {
                        app.one_pane_changed();
                    }
                    self.views_dirty.set(true);
                }
            }
            Cmd::ViewsRead => self.views_dirty.set(true),
            Cmd::WantRepos(wanted) => {
                self.repos_wanted = wanted;
                if let Some(app) = self.app.clone() {
                    app.set_wants_repos(wanted);
                }
            }
            Cmd::MemoryWarning => {
                for kept in std::mem::take(&mut self.chats_kept) {
                    self.evict_chat(kept);
                }
                if (self.target.is_none() || self.terminal_covered || !self.platform.shown()) && self.app.as_ref()
                    .is_some_and(|app| app.fit_mobile_atlases(false, MOBILE_ATLAS_SIDE)) {
                    self.finish_idle_uploads();
                }
            }
            Cmd::ListViews(listed, viewport) => {
                if let Some((width, height, scale)) = viewport {
                    self.list_viewport = viewport;
                    if self.target.is_none() {
                        self.platform.set_viewport(width, height, scale);
                    }
                }
                let was_listed = std::mem::replace(&mut self.views_listed, listed);
                self.observation_changed();
                if listed && !was_listed && !self.platform.shown() {
                    self.refresh_layout();
                }
                // What changed while nobody looked is made now.
                if listed {
                    self.views_dirty.set(true);
                    if matches!(self.conn, Conn::Attaching) && self.list_viewport.is_some() {
                        self.start_attach();
                    }
                }
            }
            Cmd::WantScreen(wanted) => {
                self.screen_wanted = wanted;
                // Made at once rather than at the next paint, and sent even
                // when they read as the ones left from before.
                self.screen_dirty = wanted;
                self.screen_fresh = wanted;
            }
        }
    }

    /// A scheme chosen off screen or while the link is down reaches the
    /// server only from a terminal on show, over a link that is up: told
    /// when both hold, kept until then. (Applying it again would not tell
    /// it: the App has it.)
    fn tell_palette(&mut self, app: &Rc<App<MobilePlatform, SshLink>>) {
        if self.palette_untold && self.palette_tellable() {
            self.palette_untold = false;
            app.advise_palette();
        }
    }

    /// The App tells the server a scheme as it is applied.
    fn palette_tellable(&self) -> bool {
        self.platform.shown() && self.link.as_ref().is_some_and(|link| link.is_open())
    }

    fn apply_palette(app: &Rc<App<MobilePlatform, SshLink>>, notify: &Arc<dyn Notify>, scheme: Option<&str>) {
        let palette = match scheme {
            None => None,
            Some(json) => match thinkterm_web::settings::SchemeColors::parse(json).and_then(|c| c.to_palette()) {
                Ok(palette) => Some(palette),
                Err(err) => {
                    notify.on_log(format!("scheme: {err}"));
                    return;
                }
            },
        };
        app.set_terminal_palette(palette);
    }

    fn apply_fallback(&self, app: &Rc<App<MobilePlatform, SshLink>>) {
        let read = |json: &str| {
            thinkterm_web::settings::SchemeColors::parse(json)
                .and_then(|colors| colors.to_palette())
                .map_err(|err| self.notify.on_log(format!("scheme: {err}")))
                .ok()
        };
        let fallback = match self.fallback.as_deref() {
            None => None,
            Some(scheme) => {
                let Some(scheme) = read(scheme) else {
                    return;
                };
                Some(scheme)
            }
        };
        app.set_fallback_palette(fallback, self.unchosen.as_deref().and_then(read));
    }

    fn view(&self, name: &str) -> String {
        if name == "tasks" {
            return self.chat.as_ref().map_or_else(|| "null".into(), |chat| json(&chat.model.tasks_view()));
        }
        if let Some(rest) = name.strip_prefix("task_agent:") {
            let page = rest
                .split_once(':')
                .and_then(|(index, run)| Some((index.parse::<usize>().ok()?, run)))
                .and_then(|(index, run)| self.chat.as_ref()?.model.task_agent_page(run, index));
            return page.map_or_else(|| "null".into(), |page| json(&page));
        }
        let Some(app) = &self.app else {
            return "null".into();
        };
        match name {
            "tabs" => json(&app.tabs_view()),
            "threads" => json(&app.threads_view()),
            "tree" => json(&app.tree_view()),
            "sidebar" => json(&app.sidebar_view()),
            "navs" => json(&app.navs_view()),
            "panes" => json(&app.panes_view()),
            "agents" => {
                // A restored pane can precede the agent listing. An empty
                // list is conclusive only once that listing has arrived.
                #[derive(serde::Serialize)]
                struct PhoneAgents {
                    #[serde(flatten)]
                    agents: thinkterm_web::agents::AgentsView,
                    known: bool,
                }
                json(&PhoneAgents { agents: app.agents_view(), known: app.agents_known() })
            }
            "status" => json(&app.status_view()),
            "layout" => app.layout_view(),
            "strings" => json(&thinkterm_web::views::strings()),
            // A pane's sub-tasks, every one: "subtasks:<pane>".
            other => match other.strip_prefix("subtasks:").and_then(|pane| pane.parse().ok()) {
                Some(pane) => json(&app.subtasks_view(pane)),
                None => "null".into(),
            },
        }
    }

    fn terminals_folder(&self) -> Option<String> {
        self.app.as_ref().and_then(|app| app.focused_folder())
    }

    // Queue both parts on the same dial. A cancelled Files request or a
    // redial drops the receiver, so a late reply cannot start a new listing.
    fn ask_terminal_folder(&mut self, request: u32, pane: Option<usize>) {
        use codec::{GetPaneWorkingDirectory, Pdu};
        use thinkterm_session::host::PduLink;

        let Some(link) = self.link.as_ref().filter(|link| link.is_open()) else {
            return self.say_of_files(Said::lost(request));
        };
        let (mut send, folder) = tokio::sync::oneshot::channel();
        if let (Some(pane_id), Some(server_id)) = (pane, link.lease().server_id.clone()) {
            let reply = link.request(Pdu::GetPaneWorkingDirectory(GetPaneWorkingDirectory { server_id, pane_id }));
            let _ = self.pool.spawner().spawn_local(async move {
                let answer = tokio::select! {
                    _ = send.closed() => return,
                    answer = reply => answer,
                };
                let path = match answer {
                    Ok(Pdu::GetPaneWorkingDirectoryResponse(r)) if r.pane_id == pane_id => r.directory,
                    Ok(_) => None, // Includes an older mux rejecting the request.
                    Err(_) => return,
                };
                let _ = send.send(path);
            });
        } else {
            let _ = send.send(None);
        }
        self.ask_files(Ask::Terminal { request, folder });
    }

    /// Asks the host for the files page; with no connection to ask on, it is
    /// lost at once.
    fn ask_files(&mut self, ask: Ask) {
        let request = ask.request();
        let given_up = matches!(ask, Ask::Cancel(_));
        if !given_up {
            self.limit_idle_chats(true);
        }
        let went = self.link.as_ref().and_then(|link| link.ask_files(ask));
        match went {
            _ if given_up => self.files.forget(request),
            Some(dial) => self.files.asked(request, dial),
            None => self.say_of_files(Said::lost(request)),
        }
    }

    fn say_of_files(&self, said: Said) {
        self.notify.on_published("files".into(), said.json(self.upload_connection()));
    }

    /// What the files page asked on `dial`, or on any, is not answered.
    fn files_lost(&mut self, dial: Option<u64>) {
        for lost in self.files.lost(dial) {
            self.say_of_files(lost);
        }
    }

    // Forgetting a key leaves the live connection up. A file still being
    // prepared for a folder chosen under the old key must not start later.
    fn forget_file_destinations(&mut self) {
        self.files_lost(None);
        self.files.forget_folder();
        self.cancel_preparations();
    }

    /// Upload `id` is over: where it is on the host, or why it is not,
    /// for the shell to read (`Core::upload_status`).
    fn upload_ended(&mut self, id: u64, result: Result<String, String>) {
        self.upload_hosts.remove(&id);
        self.upload_dials.remove(&id);
        if let Err(reason) = &result {
            self.upload_panes.remove(&id);
            if let Some(DraftUpload::Uploading { discard, sent_all, .. }) = self.draft_uploads.remove(&id) {
                // With no receipt we have no safe path to remove. Warn now,
                // even if the user later retries or closes the failed draft.
                if (discard || sent_all) && reason != "cancelled" {
                    self.draft_cleanup_failed();
                }
            }
        }
        if let Ok(mut published) = self.published.lock() {
            if let Some(upload) = published.uploads.get_mut(&id) {
                upload.done = true;
                match result {
                    Ok(path) => upload.path = path,
                    Err(error) => upload.error = error,
                }
            }
        }
    }

    fn upload_connection(&self) -> Option<String> {
        use thinkterm_session::host::PduLink;
        let ssh = self.ssh.as_ref()?;
        let (host, port, user) = self.last_host.as_ref()?;
        if (host, *port, user) != (&ssh.host, ssh.port, &ssh.user) {
            return None;
        }
        let link = self.link.as_ref().filter(|link| link.is_open())?;
        Some(format!("{}:{}", self.link_serial, link.connection_generation()))
    }

    /// Retire unfinished selections even if the same fingerprint is
    /// restored before the picker finishes copying the file.
    fn cancel_preparations(&mut self) {
        for id in self.upload_hosts.keys() {
            self.upload_panes.remove(id);
        }
        self.upload_hosts.clear();
    }

    fn upload_owner(&self) -> Option<UploadOwner> {
        let host = self.ssh.as_ref()?;
        Some(UploadOwner {
            host: host.host.clone(),
            port: host.port,
            user: host.user.clone(),
            fingerprint: host.known_host.clone()?,
        })
    }

    fn draft_cleanup_failed(&self) {
        self.notify.on_published("draft_cleanup_failed".into(), String::new());
    }

    fn finish_chat_upload(&mut self, id: u64, discard: bool) {
        let Some(draft) = self.draft_uploads.remove(&id) else { return };
        self.upload_panes.remove(&id);
        if let Ok(mut published) = self.published.lock() {
            published.uploads.remove(&id);
        }
        match draft {
            // Still on its way, it goes into no message, whatever the app
            // says: what lands is taken away again, and where that cannot be
            // checked the person is warned (`upload_ended`). The final reply
            // may already be on its way to the core.
            DraftUpload::Uploading { owner, discard: given_up, sent_all }
                if discard || self.upload_dials.contains_key(&id) =>
            {
                self.draft_uploads.insert(id, DraftUpload::Uploading { owner, discard: true, sent_all });
                if !given_up {
                    if let Some(link) = &self.link {
                        link.cancel_upload(id);
                    }
                }
            }
            // Only an uncancelled, completed upload can be sent or kept.
            // A subsequent finish(false) cannot retract a pending cleanup.
            DraftUpload::Ready(..) if !discard => {}
            DraftUpload::Ready(owner, file) => {
                let dial = self.link.as_ref()
                    .filter(|_| owner.is_some() && owner == self.upload_owner())
                    .and_then(|link| link.discard_draft(id, file));
                if let Some(dial) = dial {
                    self.draft_uploads.insert(id, DraftUpload::Removing(dial));
                } else {
                    self.draft_cleanup_failed();
                }
            }
            pending => { self.draft_uploads.insert(id, pending); }
        }
    }

    fn end_cleanup(&mut self, dial: Option<u64>) {
        let before = self.draft_uploads.len();
        self.draft_uploads.retain(|_, draft| {
            !matches!(draft, DraftUpload::Removing(on) if dial.is_none_or(|d| d == *on))
        });
        if self.draft_uploads.len() < before {
            self.draft_cleanup_failed();
        }
    }

    /// The uploads under way on `dial` end, for `reason`: its connection
    /// ended, and took its side of them with it.
    fn end_uploads_on(&mut self, dial: u64, reason: &str) {
        self.end_cleanup(Some(dial));
        let on: Vec<u64> = self.upload_dials.iter().filter(|(_, on)| **on == dial).map(|(id, _)| *id).collect();
        for id in on {
            self.upload_ended(id, Err(reason.to_string()));
        }
    }

    /// Every upload not yet over ends, for `reason`.
    fn end_unfinished_uploads(&mut self, reason: &str) {
        self.end_cleanup(None);
        let mut unfinished: std::collections::HashSet<u64> = self
            .published
            .lock()
            .map(|published| published.uploads.iter().filter(|(_, upload)| !upload.done).map(|(id, _)| *id).collect())
            .unwrap_or_default();
        // A removed chip no longer polls for status, but an upload might
        // still be finishing or waiting for the host to confirm cancellation.
        unfinished.extend(self.upload_dials.keys().copied());
        for id in unfinished {
            self.upload_ended(id, Err(reason.to_string()));
        }
    }

    fn fail(&mut self, message: String) {
        self.stats.errors += 1;
        self.stats.last_error = message.clone();
        self.notify.on_log(message);
    }

    /// The other address of the host's the connection went through, if it
    /// went through one: told the shell as it changes (`Notify::on_published`,
    /// "via", empty for none), on each dial and each close -- the App's own
    /// redial among them, which leaves the status as it was.
    fn set_via(&mut self, via: Option<String>) {
        if via != self.via {
            self.notify.on_published("via".into(), via.clone().unwrap_or_default());
            self.via = via;
        }
    }

    /// Whether QUIC carries the connection (`quic`): told the shell as it
    /// changes (`Notify::on_published`, "transport", "quic" or empty), as
    /// "via" is.
    fn set_quic(&mut self, quic: bool) {
        if quic != self.quic {
            let said = if quic { "quic" } else { "" };
            self.notify.on_published("transport".into(), said.into());
            self.quic = quic;
        }
    }

    /// Whether a connection may move to QUIC: the shell's `quic` setting,
    /// off unless it turns it on.
    fn quic_allowed(&self) -> bool {
        self.setting_on("quic")
    }

    /// Whether a connection signed in to through the app's own tailnet node
    /// may move to QUIC through the node: the shell's `quic_tailnet`
    /// setting, off unless it turns it on, and only with `quic` on too.
    fn quic_tailnet_allowed(&self) -> bool {
        self.quic_allowed() && self.setting_on("quic_tailnet")
    }

    /// Whether the shell set `key` to "true".
    fn setting_on(&self, key: &str) -> bool {
        self.settings
            .iter()
            .rev()
            .find(|(set, _)| set == key)
            .is_some_and(|(_, value)| value == "true")
    }

    fn set_status(&mut self, status: &str) {
        if self.status != status {
            self.status = status.to_string();
            self.notify.on_status(self.status.clone());
            self.views_dirty.set(true);
        }
    }

    fn request_frame(&mut self) {
        self.stats.frames_requested += 1;
        self.platform.request_frame();
    }

    // ----- connection -----

    fn connect(&mut self, params: ConnectParams, painter: Box<dyn GlyphPainter>) -> Result<()> {
        self.disconnect();
        // No host's cards on another's tabs: the built-in ones until this
        // host's are read. The same host again keeps its own meanwhile.
        let host = (params.ssh.host.clone(), params.ssh.port, params.ssh.user.clone());
        if self.last_host.as_ref() != Some(&host) || self.last_pin != params.ssh.known_host {
            self.cancel_preparations();
            self.last_pin = params.ssh.known_host.clone();
            self.monitor.forget_host();
            self.show_icons(icons::catalog());
            self.last_host = Some(host);
            // Another host's panes are other agents.
            self.chats_kept.clear();
            self.pending_sends.clear();
        }
        let mut params = params;
        params.ssh.quic = self.quic_allowed();
        params.ssh.quic_tailnet = self.quic_tailnet_allowed();
        self.device_id = params.device_id.clone();
        self.fonts = Some(Rc::new(load_fonts(&params.font_paths)?));
        self.size_pt = params.size_pt;
        self.glyph_platform = Some(Rc::new(GlyphSeams::new(painter)));
        self.ssh = Some(params.ssh.clone());
        // As the App's own redial: only where the person lets it.
        self.redialing = self.auto_reconnect();
        self.redial_lasting = false;
        self.redial_wait = REDIAL_FIRST;
        self.redial_tries = 0;
        // A chat on show opens again once this is up: it says so meanwhile.
        if let Some(chat) = self.chat.as_mut() {
            chat.model.lost();
            self.publish_chat();
        }
        self.dial(params.ssh)
    }

    /// Dial `ssh` on a link of its own; what comes of it is `Cmd::Dialed`.
    fn dial(&mut self, ssh: SshParams) -> Result<()> {
        let tx = self.cmd_tx.clone();
        let serial = self.link_serial;
        let deliver: Box<dyn Fn(u64) -> Box<dyn Fn(Net) + Send>> = Box::new(move |dial| {
            let tx = tx.clone();
            Box::new(move |net| {
                let _ = tx.send(Cmd::Net { serial, dial, net });
            })
        });
        let link = SshLink::new(ssh.clone(), deliver);
        let dial = link.connect();
        self.link = Some(link);
        self.set_via(None);
        self.set_quic(false);
        self.conn = Conn::Connecting;
        self.set_status(&format!("connecting to {}@{}:{}", ssh.user, ssh.host, ssh.port));
        let tx = self.cmd_tx.clone();
        self.pool
            .spawner()
            .spawn_local(async move {
                let outcome = dial.await.map_err(|e| format!("{e:#}"));
                let _ = tx.send(Cmd::Dialed { serial, outcome });
            })
            .map_err(|e| anyhow!("spawning the dial: {e}"))?;
        Ok(())
    }

    /// End the connection. The App goes with it; its GPU state comes back
    /// to the core so the next connection (or the demo) can draw. The
    /// surface, if lent, is dropped: the shell re-attaches it by calling
    /// `attach_surface` again, which is what it does on any change anyway.
    fn disconnect(&mut self) {
        network::note(|s| {
            s.chat_end(None);
            s.disconnected();
        });
        // What was on its way goes with the connection: its word that it
        // ended would come from the old link, and be dropped below.
        self.end_submission_unanswered();
        self.end_unfinished_uploads("disconnected");
        // A chat on show has no channel without it: it says so, rather than
        // take words it cannot send. The next connection opens it again.
        self.chat_redial_at = None;
        if let Some(chat) = self.chat.as_mut() {
            chat.model.ended(false, "disconnected");
            self.publish_chat();
        }
        // The chats left lose their channels with it.
        self.forget_kept_channels();
        // Invalidate queued completions even if no new connection follows,
        // or the next connect fails before it can create its link.
        self.link_serial += 1;
        self.attaching = false;
        // Nothing is dialled again by itself after this: a connect arms it,
        // and gives the login again (none is kept meanwhile).
        self.redialing = false;
        self.redial_at = None;
        self.ssh = None;
        // Its close is dropped as an earlier link's (the serial above): the
        // address it went through goes now, and the way it went.
        self.set_via(None);
        self.set_quic(false);
        if let Some(link) = self.link.take() {
            link.shutdown();
        }
        self.monitor.disconnected(&*self.notify);
        // The next connection may be to another host: nothing of where the
        // page was on this one is kept.
        self.files_lost(None);
        self.files = Default::default();
        self.agent_runs.lost_sight();
        if let Some(app) = self.app.take() {
            self.observed_runs = app.take_observed_runs();
            // A tab it zoomed for want of room is the next App's to put
            // back, should that be on the same server.
            self.one_pane_zoomed = app.one_pane_zoomed().zip(app.server_id()).map(|(zoomed, server)| (server, zoomed));
            // And the server's scheme, for the next App there to start with.
            if let Some(kept) = app.server_id().zip(app.server_palette()) {
                self.server_palette = Some(kept);
            }
            // Cut the link's hold on the App, then let every task on the
            // wire see the link gone and finish, so nothing but this
            // handle is left holding it.
            app.retire();
            self.pool.run_until_stalled();
            // The device, the pipeline and the surface come back to the
            // core for the next connection (or the demo).
            match App::into_gpu(app) {
                Ok(gpu) => self.gpu = Some(gpu),
                Err(app) => {
                    // Something still holds the App. It must never draw
                    // again on a window the shell may release: take the
                    // surface from it and unhook its frame handler, then
                    // remake the GPU state on the target still attached.
                    app.with_gpu(|gpu| gpu.detach_surface());
                    self.platform.set_frame_handler(Box::new(|| {}));
                    drop(app);
                    self.gpu = None;
                    self.notify
                        .on_log("the App was still in use; remaking the GPU state".into());
                    self.remake_gpu();
                }
            }
            // Every timer and interval belonged to that App.
            self.platform.clear_timers();
            self.views_dirty.set(true);
        }
        if self.target.is_none() {
            self.gpu = None;
            self.gpu_poll_at = None;
        }
        self.fonts = None;
        self.glyph_platform = None;
        self.conn = Conn::Idle;
    }

    /// A fresh device and swapchain on the surface the shell still lends,
    /// for when the old ones went away with a retired App.
    fn remake_gpu(&mut self) {
        let Some(target) = self.target.as_ref() else {
            return;
        };
        let (layer, width, height) = (target.layer, target.width, target.height);
        let made = self.surface_from_layer(layer).and_then(|surface| {
            futures::executor::block_on(Gpu::for_viewport(gpu_instance(), Some(surface), width, height))
        });
        match made {
            Ok(gpu) => {
                let info = gpu.adapter_info.name.clone();
                self.gpu = Some(gpu);
                self.notify.on_log(format!("gpu ready again: {info}"));
            }
            Err(err) => {
                self.target = None;
                self.notify.on_log(format!(
                    "remaking the GPU state failed: {err:#} -- attach the surface again"
                ));
            }
        }
    }

    /// Start with the size that settings replay will apply to this connection.
    fn attach_font_pt(&self) -> f64 {
        self.settings.iter().find(|(key, _)| key == "font")
            .and_then(|(_, json)| serde_json::from_str::<thinkterm_web::settings::FontMode>(json).ok())
            .and_then(|mode| mode.pinned_pt())
            .unwrap_or(self.size_pt)
    }

    /// Whether a lost connection is dialled again by itself: the shell's
    /// `auto-reconnect` setting, on unless it says otherwise.
    fn auto_reconnect(&self) -> bool {
        self.settings
            .iter()
            .rev()
            .find(|(key, _)| key == "auto-reconnect")
            .is_none_or(|(_, value)| value != "false")
    }

    /// A dial that came to nothing before its App was up: made again after
    /// a wait, unless what failed would fail again (the login refused, the
    /// host's key to approve, no ThinkTerm there), or it was tried enough;
    /// then a tap makes it again, or (when it was only tried enough) the
    /// phone coming back.
    /// True when it is to be made again: the status then reads as a dial on
    /// its way ("connecting to …"), so a phone keeps its connection up
    /// meanwhile, and takes it through the background as a dial.
    fn dial_failed(&mut self, reason: &str) -> bool {
        if !self.redialing || self.app.is_some() {
            return false;
        }
        // A dial's failure is told twice (its link closes, its dial ends):
        // once is counted.
        if self.redial_at.is_some() {
            return true;
        }
        let said = reason.to_ascii_lowercase();
        let lasting = crate::ssh::SIGN_IN_LASTING
            .iter()
            .chain(&[
                "no thinkterm on the host",
                "no thinkterm answers on the host",
                "no session server is running on the host",
                "runs a newer thinkterm",
                "runs an older thinkterm",
                "is an older version",
            ])
            .any(|word| said.contains(word));
        if lasting {
            self.redial_lasting = true;
        }
        if lasting || self.redial_tries >= REDIAL_TRIES {
            self.redial_at = None;
            return false;
        }
        self.redial_tries += 1;
        self.redial_at = Some(Instant::now() + self.redial_wait);
        if let Some(ssh) = &self.ssh {
            // As the dial itself reads (the card names an unsaved host by
            // it); why it failed goes to the log.
            self.set_status(&format!("connecting to {}@{}:{}", ssh.user, ssh.host, ssh.port));
        }
        self.notify
            .on_log(format!("dialling again in {} s: {reason}", self.redial_wait.as_secs()));
        let limit = if self.observed() || self.redial_wait < REDIAL_MOST { REDIAL_MOST } else { UNOBSERVED_REDIAL_MOST };
        self.redial_wait = (self.redial_wait * 2).min(limit);
        true
    }

    /// The failed dial made again, once its wait is over.
    fn redial_if_due(&mut self) {
        if self.redial_at.is_none_or(|at| Instant::now() < at) {
            return;
        }
        self.redial_at = None;
        let Some(ssh) = self.ssh.clone() else {
            return;
        };
        if self.app.is_some() || !matches!(self.conn, Conn::Disconnected(_)) {
            return;
        }
        // What the last link may still say is not this one's.
        self.link_serial += 1;
        self.attaching = false;
        if let Some(link) = self.link.take() {
            link.shutdown();
        }
        if let Err(err) = self.dial(ssh) {
            self.fail(format!("redial: {err:#}"));
            self.conn = Conn::Disconnected(format!("{err:#}"));
            self.set_status(&format!("failed: {err:#}"));
        }
    }

    fn on_dialed(&mut self, serial: u64, outcome: Result<(), String>) {
        if serial != self.link_serial {
            return;
        }
        match outcome {
            Ok(()) => {
                self.conn = Conn::Attaching;
                self.set_status("connected; attaching");
                self.start_attach();
            }
            Err(err) => {
                self.fail(format!("dial: {err}"));
                self.conn = Conn::Disconnected(err.clone());
                self.link = None;
                if !self.dial_failed(&err) {
                    self.set_status(&format!("failed: {err}"));
                    self.chat_off(&err);
                }
            }
        }
    }

    fn on_net(&mut self, serial: u64, dial: u64, net: Net) {
        if serial != self.link_serial {
            // A thread of an earlier link, saying its goodbyes: the link
            // it speaks for is gone, and the current one must not hear
            // them as its own.
            if let Net::Closed(reason) = net {
                self.notify
                    .on_log(format!("an earlier connection ended: {reason}"));
            }
            return;
        }
        let Some(link) = self.link.clone() else {
            return;
        };
        let earlier = !link.is_dial(dial);
        match net {
            // A dial of this link's since shut down or replaced: what it
            // says of its transport is not the current dial's, and its close
            // would fail the dial now on its way. Its uploads end with it.
            Net::Connected { .. } | Net::Via(_) | Net::Data(_)
            | Net::HostKeyRequired { .. } | Net::HostKeyChanged(_) if earlier => {}
            // The session beside QUIC signed in to again: the server status
            // page's runs that failed with the one before open on it.
            Net::Window { upload } => {
                if !earlier { link.window_moved(upload, Instant::now()); }
            }
            Net::Via(via) => {
                self.set_via(via);
                self.monitor.side_back(&link, &*self.notify);
            }
            // A chat's channel of a dial before is no chat of this one's.
            Net::ChatLine { .. } | Net::ChatEnded { .. } if earlier => {}
            Net::MonitorOpened { .. } | Net::MonitorLines { .. } | Net::MonitorEnded { .. } if earlier => {}
            Net::MonitorOpened { generation, latency_ms } => self.monitor.opened(generation, latency_ms),
            Net::MonitorLines { generation, lines } => self.monitor.lines(generation, lines, &*self.notify),
            Net::MonitorEnded { generation, reason } => self.monitor.ended(generation, reason, &*self.notify),
            // A late listing must not be stamped with the new connection.
            Net::Files(_) if earlier => self.files_lost(Some(dial)),
            Net::Files(said) => {
                if self.files.takes(&said) {
                    self.say_of_files(said);
                }
            }
            // Let go of before it ended by itself -- by the App, which gave
            // up on it and may be dialling again -- what went with it goes
            // now: its uploads, and the rest unless a dial since has come
            // up and said its own. That one's uploads are its own.
            Net::Closed(reason) if earlier => {
                if link.is_open() {
                    self.files_lost(Some(dial));
                    self.end_uploads_on(dial, &reason);
                } else {
                    self.connection_gone(&reason, Some(dial));
                }
                self.notify.on_log(format!("an earlier dial ended: {reason}"));
            }
            Net::Connected { via, quic, windows } => {
                self.platform.set_host_windows(windows);
                self.set_via(via);
                self.set_quic(quic.is_some());
                if quic.is_some() {
                    self.notify.on_log("connected over QUIC".into());
                }
                link.opened(quic);
                // The server status page's channels went with the last.
                self.monitor.connected(&link, &*self.notify);
                // A scheme still untold for want of a link goes now.
                if let Some(app) = self.app.clone() {
                    self.tell_palette(&app);
                }
                // A chat on show lost its channel with the last connection,
                // and the chats left theirs.
                self.forget_kept_channels();
            }
            Net::ChatLine { generation, line } => {
                if let Some(chat) = self.chat.as_mut().filter(|chat| chat.generation == generation) {
                    if let Ok(event) = serde_json::from_str::<thinkterm_agent_chat::Ev>(&line) {
                        if let thinkterm_agent_chat::Ev::Submission { request, accepted } = &event {
                            if self.pending_submission.as_ref().is_some_and(|s| s.request == *request) {
                                self.end_submission(*accepted);
                            }
                            return;
                        }
                        // Older hosts join their best guess without asking.
                        // Retire that generation before history or a rename
                        // can make it look like a confirmed conversation.
                        if matches!(&event, thinkterm_agent_chat::Ev::Hello { agent, guessed: true, .. } if agent == "codex") {
                            if let Some(link) = &self.link { link.chat_close(generation); }
                            chat.generation = 0;
                            chat.model.apply(thinkterm_agent_chat::Ev::Error {
                                need: Some(thinkterm_agent_chat::Need::CodexThread),
                                message: thinkterm_agent_chat::CODEX_UNCERTAIN.into(),
                                can_load: false,
                            });
                            self.chat_ended(false, thinkterm_agent_chat::CODEX_UNCERTAIN);
                            self.publish_chat();
                            return;
                        }
                        let rebound = match &event {
                            thinkterm_agent_chat::Ev::Ask { ask }
                                if chat.agent == "codex" && ask.id.starts_with(thinkterm_agent_chat::CODEX_PICK)
                                    && chat.model.binding().is_some() =>
                            {
                                // The previous channel may have left an empty
                                // binding, on which the shell cannot answer.
                                chat.leave_codex(&mut self.pending_sends);
                                true
                            }
                            thinkterm_agent_chat::Ev::Conversation { id } if chat.model.binding() != Some(id.as_str()) => {
                                if chat.agent == "codex" && id.is_empty() {
                                    // Codex's conversation went (its terminal
                                    // left, or the thread closed): what it
                                    // held is put aside first, not wiped.
                                    chat.leave_codex(&mut self.pending_sends);
                                    // Retire this generation immediately. The legacy
                                    // CodexThread error and EOF that follow belong to
                                    // it and must not stop the replacement channel.
                                    chat.model.apply(event);
                                    chat.generation = 0;
                                    self.chat_ended(false, "the Codex conversation closed");
                                    self.publish_chat();
                                    return;
                                } else if chat.agent == "codex" {
                                    chat.bind_codex(id, &mut self.pending_sends);
                                }
                                true
                            }
                            thinkterm_agent_chat::Ev::Binding { id, .. } => chat.model.binding() != Some(id.as_str()),
                            _ => false,
                        };
                        let change = chat.model.event_change(event);
                        if change == ViewChange::Tasks {
                            // Only the background tasks changed: their line,
                            // not the whole chat again (a run of many agents
                            // changes every second).
                            let line = serde_json::json!({
                                "subscription": chat.subscription,
                                "pane": chat.pane,
                                "binding": chat.model.binding(),
                                "revision": chat.model.tasks_revision(),
                                "tasks": chat.model.tasks_line(),
                            });
                            self.notify.on_published("chat_tasks".into(), line.to_string());
                            return;
                        }
                        if rebound { self.end_submission_unanswered(); }
                        // What was said while it connected goes once it is.
                        self.chat_send_held();
                        // Lines close together are shown together.
                        if self.chat_owed != Some(ViewChange::Snapshot) {
                            self.chat_owed = Some(change);
                        }
                        self.publish_chat_owed();
                    }
                } else if let Some(kept) = self.chats_kept.iter_mut().find(|kept| kept.channel.is_some_and(|(open, _)| open == generation)) {
                    // A chat left, kept up to date to show again as it is.
                    kept.model.line(&line);
                }
            }
            Net::ChatEnded {
                generation,
                missing,
                reason,
            } => {
                if self.chat.as_ref().is_some_and(|chat| chat.generation == generation) {
                    self.chat_ended(missing, &reason);
                    self.publish_chat();
                    // A channel that never opened is most often a connection
                    // gone quiet: looked at, and dialled again if it is.
                    if reason.contains("timed out") {
                        self.probe_session();
                    }
                } else if let Some(kept) = self.chats_kept.iter_mut().find(|kept| kept.channel.is_some_and(|(open, _)| open == generation)) {
                    // A chat left lost its channel: opened again, it opens
                    // a new one.
                    kept.channel = None;
                }
            }
            Net::Data(bytes) => {
                self.stats.bytes_in += bytes.len() as u64;
                if let Err(err) = link.feed(&bytes) {
                    self.fail(format!("link: {err:#}"));
                    link.closed(format!("{err:#}"));
                }
            }
            Net::HostKeyChanged(change) => self.notify.on_host_key_changed(
                change.request_id, change.expected, change.fingerprint, change.jump,
            ),
            Net::HostKeyRequired {
                request_id,
                fingerprint,
                jump,
                address,
            } => self.notify.on_host_key_required(request_id, fingerprint, jump, address.unwrap_or_default()),
            Net::Stderr(text) => self.notify.on_log(format!("remote: {}", text.trim_end())),
            Net::Exit(code) => self
                .notify
                .on_log(format!("remote command exited with {code}")),
            Net::TabIcons(Ok(cards)) => self.show_icons(cards),
            Net::TabIcons(Err(err)) => self.notify.on_log(format!("tab icons: {err}")),
            Net::UploadProgress { id, sent, total } => {
                if sent == total {
                    if let Some(DraftUpload::Uploading { sent_all, .. }) = self.draft_uploads.get_mut(&id) {
                        *sent_all = true;
                    }
                }
                if let Ok(mut published) = self.published.lock() {
                    if let Some(upload) = published.uploads.get_mut(&id) {
                        (upload.sent, upload.total) = (sent, total);
                    }
                }
            }
            Net::DraftDiscarded { id, removed } => {
                if self.draft_uploads.remove(&id).is_some() && !removed {
                    self.draft_cleanup_failed();
                }
            }
            Net::Uploaded { id, result, draft } => {
                if !earlier { link.upload_ended(result.is_ok()); }
                if let Some(file) = draft {
                    if let Some(DraftUpload::Uploading { owner, discard, .. }) = self.draft_uploads.remove(&id) {
                        self.draft_uploads.insert(id, DraftUpload::Ready(owner, file));
                        if discard { self.finish_chat_upload(id, true); }
                    }
                }
                self.upload_ended(id, result);
            }
            Net::Closed(reason) => {
                // Its own uploads: one on a dial given up on before it ends
                // with that dial, which may yet get it there. Every one
                // ends only with the link (`disconnect`, `attach_failed`).
                self.connection_gone(&reason, Some(dial));
                if self.app.is_none() {
                    self.conn = Conn::Disconnected(reason.clone());
                    // Gone before its App was up, which would have dialled
                    // again: this dial is made again here.
                    if !self.dial_failed(&reason) {
                        self.set_status(&format!("disconnected: {reason}"));
                        self.chat_off(&reason);
                    }
                }
                // With an App up, its close handler takes it from here:
                // it schedules the redial and reattaches on the same pane.
                link.closed(reason);
            }
        }
    }

    /// What went with a connection that ended: the shell's word of the way
    /// it went, the server status page's channels, what was on its way --
    /// the uploads on `dial`, or every one -- and the chats' channels.
    fn connection_gone(&mut self, reason: &str, dial: Option<u64>) {
        self.set_via(None);
        self.set_quic(false);
        self.monitor.disconnected(&*self.notify);
        self.files_lost(dial);
        match dial {
            Some(dial) => self.end_uploads_on(dial, reason),
            None => self.end_unfinished_uploads(reason),
        }
        self.forget_kept_channels();
        if self.chat.is_some() {
            self.chat_cut(reason);
            self.publish_chat();
        }
    }

    /// Put `cards` on the tabs, for the App and the shell's drawing.
    fn show_icons(&mut self, cards: thinkterm_tab_icons::WireCatalog) {
        if !self.icons.set(cards) {
            return;
        }
        if let Some(app) = &self.app {
            if let Err(err) = app.set_tab_icons(&self.icons.json()) {
                self.notify.on_log(format!("tab icons: {err}"));
            }
        }
        // The shell redraws the cards when it sees the views move.
        self.views_dirty.set(true);
    }

    fn attach_viewport(&self) -> Option<(u32, u32, f64)> {
        self.target.as_ref().map(|t| (t.width, t.height, t.scale)).or(self.list_viewport)
    }

    /// The link is up: attach to the server's active pane at the grid the
    /// surface holds (measured with the glyph metrics for this screen).
    fn start_attach(&mut self) {
        let (Some(link), Some(fonts)) = (self.link.clone(), self.fonts.clone()) else {
            return;
        };
        if self.attaching {
            // The one in flight attaches to whatever surface is there
            // when it lands; the App resizes to it then.
            return;
        }
        if self.gpu.is_none() && !(self.views_listed && self.list_viewport.is_some()) {
            // Not a failure: the surface's arrival attaches.
            self.notify.on_log("connected before the surface; attaching when it comes".into());
            return;
        }
        let viewport = self.attach_viewport();
        let scale = viewport.map(|(_, _, scale)| scale).unwrap_or(1.0);
        let dpi = (self.platform.units_per_inch() * scale) as u32;
        let size_pt = self.attach_font_pt();
        let metrics = match fonts.metrics(size_pt, dpi) {
            Ok(m) => thinkterm_web::glyphs::RenderMetrics::with_font_metrics(&m),
            Err(err) => {
                self.fail(format!("font metrics: {err:#}"));
                return;
            }
        };
        let (cw, ch) = (
            metrics.cell_size.width as u32,
            metrics.cell_size.height as u32,
        );
        let size = viewport.and_then(|(width, height, _)| {
            grid_for(width.saturating_sub(2 * cw), height, cw, ch).map(|(cols, rows)| {
                wezterm_term::TerminalSize {
                    rows,
                    cols,
                    pixel_width: cols * cw as usize,
                    pixel_height: rows * ch as usize,
                    dpi,
                }
            })
        });
        self.notify.on_log(format!(
            "cell {cw}x{ch} px at {} pt, {dpi} dpi; reporting {:?}",
            size_pt,
            size.map(|s| (s.cols, s.rows))
        ));
        // The identity the server compares leases against, derived from
        // the install's id so it survives a relaunch.
        let (epoch, id) = stable_identity(&self.device_id);
        let me = thinkterm_proto::ClientId {
            hostname: if cfg!(target_os = "android") { "android" } else { "ios" }.into(),
            username: "mobile".into(),
            pid: 0,
            epoch,
            id,
            ssh_auth_sock: None,
        };
        let tx = self.cmd_tx.clone();
        let serial = self.link_serial;
        self.attaching = true;
        let platform = Rc::clone(&self.platform);
        let limit_ms = self.answer_limit_ms;
        let spawned = self.pool.spawner().spawn_local(async move {
            // The connection can stay up with the server's answers stopped:
            // each end answers the other's pings by itself. Given up on, the
            // handshake fails as any other, and the link is dialled again.
            let handshake = attach(&link, size, 0, me);
            let outcome = answered_within(&*platform, limit_ms, "the handshake", || link.heard(), handshake).await;
            // Let go of at once, and why: a way to the host that did not
            // answer is not taken again on the dial after.
            if outcome.as_ref().is_err_and(|err| err.is::<thinkterm_web::attach::Unanswered>()) {
                link.shutdown_unanswered();
            }
            let outcome = outcome.map_err(|e| match e.downcast_ref::<ProtocolMismatch>() {
                Some(mismatch) => mismatch_text(mismatch, platform.host_windows()),
                None => format!("{e:#}"),
            });
            let _ = tx.send(Cmd::Attached { serial, outcome });
        });
        if let Err(err) = spawned {
            self.attaching = false;
            self.fail(format!("spawning the handshake: {err}"));
        }
    }

    fn attach_failed(&mut self, error: String) {
        network::note(|s| s.ended(&error, false));
        self.fail(format!("attach: {error}"));
        // A link lost during the handshake may already have a more specific reason.
        let reason = match &self.conn {
            Conn::Disconnected(reason) => reason.clone(),
            _ => error,
        };
        self.conn = Conn::Disconnected(reason.clone());
        if let Some(link) = self.link.take() {
            link.shutdown();
            // Its close comes to no link now, and is not heard.
            self.connection_gone(&reason, None);
        }
        if !self.dial_failed(&reason) {
            self.set_status(&format!("failed: {reason}"));
            self.chat_off(&reason);
        }
    }

    fn on_attached(&mut self, serial: u64, outcome: Result<Attached, String>) {
        if serial != self.link_serial {
            return;
        }
        self.attaching = false;
        let attached = match outcome {
            Ok(attached) => attached,
            Err(err) => {
                self.attach_failed(err);
                return;
            }
        };
        let (Some(link), Some(fonts), Some(glyph_platform)) =
            (self.link.clone(), self.fonts.clone(), self.glyph_platform.clone())
        else {
            self.attach_failed("attached without a link or fonts".into());
            return;
        };
        let viewport = self.attach_viewport();
        let scale = viewport.map(|(_, _, scale)| scale).unwrap_or(1.0);
        let gpu = if let Some(gpu) = self.gpu.take() {
            gpu
        } else if let Some((width, height, _)) = self.list_viewport {
            // The session model uses the renderer's font metrics, but a list
            // neither presents frames nor lends a surface to the device.
            match futures::executor::block_on(Gpu::for_viewport(gpu_instance(), None, width, height)) {
                Ok(gpu) => gpu,
                Err(err) => {
                    self.attach_failed(format!("preparing the listed session: {err:#}"));
                    return;
                }
            }
        } else {
            self.attach_failed("attached without a viewport".into());
            return;
        };
        let dpi = (self.platform.units_per_inch() * scale) as u32;
        let normal_side = MOBILE_ATLAS_SIDE.min(gpu.max_texture_dimension());
        let side = if gpu.has_surface() && !self.terminal_covered {
            normal_side
        } else {
            fonts.metrics(self.attach_font_pt(), dpi)
                .map(|m| thinkterm_web::glyphs::RenderMetrics::with_font_metrics(&m).idle_atlas_side(normal_side))
                .unwrap_or(normal_side)
        };
        let glyphs = GpuTexture::new(&gpu.device, Arc::clone(&gpu.queue), side, side)
            .map(Rc::new)
            .and_then(|texture| {
                GlyphCache::new(
                    Rc::clone(&fonts),
                    self.attach_font_pt(),
                    dpi,
                    texture,
                    Rc::from(""),
                    glyph_platform,
                )
            });
        let glyphs = match glyphs {
            Ok(g) => g,
            Err(err) => {
                self.gpu = self.target.as_ref().map(|_| gpu);
                self.attach_failed(format!("glyph cache: {err:#}"));
                return;
            }
        };
        let (cw, ch) = (
            glyphs.metrics.cell_size.width as u32,
            glyphs.metrics.cell_size.height as u32,
        );
        let (cols, rows) = viewport
            .and_then(|(width, height, _)| grid_for(width.saturating_sub(2 * cw), height, cw, ch))
            .unwrap_or((attached.dims.cols, attached.dims.viewport_rows));

        let host = Arc::new(AppHost::new(Rc::clone(&self.platform), link.clone()));
        host.config.set_prefetch(thinkterm_web::host::Prefetch::PHONE);
        let images = Arc::new(thinkterm_session::Lock::new(
            thinkterm_session::images::ImageStore::default(),
        ));
        let remote_tab_id = Arc::new(std::sync::atomic::AtomicUsize::new(attached.tab_id));
        let session = build_session(
            &host,
            &images,
            &remote_tab_id,
            attached.pane_id,
            attached.dims,
            &attached.title,
            attached.alt_screen,
        );
        let app = App::new(Setup {
            platform: Rc::clone(&self.platform),
            link: link.clone(),
            host: Arc::clone(&host),
            images,
            remote_tab_id,
            pane: PaneCell::new(session, &attached.title),
            gpu,
            glyphs,
            fonts,
            pane_id: attached.pane_id,
            tab_id: attached.tab_id,
            window_id: attached.window_id,
            workspace: attached.workspace.clone(),
            dpr: scale,
            cols,
            rows,
            font_pinned: true,
            boot_size_pt: self.size_pt,
            languages: vec![],
            server_version: attached.server_version.clone(),
        });
        app.set_terminal_covered(self.terminal_covered);
        app.set_answer_limit_ms(self.answer_limit_ms);
        if let Some(runs) = self.observed_runs.take() {
            app.restore_observed_runs(runs, &attached.server_id);
        }
        host.events.set_wake(app.wake());
        {
            let platform = Rc::clone(&app.platform);
            let rang = Cell::new(None::<Instant>);
            host.events.set_bell(Rc::new(move |_| {
                let now = Instant::now();
                if rang.get().is_some_and(|at| now.duration_since(at) < BELL_GAP) {
                    return;
                }
                rang.set(Some(now));
                platform.bell();
            }));
        }
        {
            // Inside the App's own call: queued, and told between commands.
            let notices = Rc::clone(&self.notices);
            host.events.set_notice(Rc::new(move |pane, title, body| {
                let mut notices = notices.borrow_mut();
                // A program saying it over and over fills nothing.
                if notices.len() >= NOTICES_KEPT {
                    notices.remove(0);
                }
                notices.push((pane, title, body));
            }));
        }
        app.set_views_observed(self.observed());
        {
            let app = Rc::clone(&app);
            link.set_push_handler(Box::new(move |pdu| app.on_push(pdu)));
        }
        {
            let app = Rc::clone(&app);
            link.set_close_handler(Box::new(move |reason| app.on_close(reason)));
        }
        {
            // Inside the App's own call: only noted here, the views are
            // made between commands (`publish_views`).
            let dirty = Rc::clone(&self.views_dirty);
            let agents = Rc::clone(&self.agents_dirty);
            app.set_on_change(Rc::new(move || {
                dirty.set(true);
                agents.set(true);
            }));
        }
        if !self.platform.shown() {
            // Made behind the screen (a reconnect while the app is in the
            // background): it looks at nothing until it is shown.
            app.visibility_changed(false);
        }
        app.composing(self.composing);
        // QUIC's are the core's own (`Cmd::SetSetting`): the App has no such
        // settings.
        for (key, value) in self.settings.iter().filter(|(key, _)| !CORE_SETTINGS.contains(&key.as_str())) {
            if let Err(err) = app.set_setting(key, value) {
                self.notify.on_log(format!("setting {key}: {err}"));
            }
        }
        if let Some(scheme) = self.palette.clone() {
            Self::apply_palette(&app, &self.notify, Some(&scheme));
        }
        if self.fallback.is_some() || self.unchosen.is_some() {
            self.apply_fallback(&app);
        }
        // The server's scheme from the connection before, on this server,
        // until it says it again: not this phone's own for a frame.
        if let Some((_, palette)) = self.server_palette.clone().filter(|(server, _)| *server == attached.server_id) {
            app.assume_server_palette(palette);
        }
        // Made off screen, it told the server no scheme it was given. A new
        // connection holds no scheme of before to undo: the desktop's is
        // its own already.
        self.palette_untold = (self.palette.is_some() || self.fallback.is_some()) && !self.platform.shown();
        if let Err(err) = app.set_tab_icons(&self.icons.json()) {
            self.notify.on_log(format!("tab icons: {err}"));
        }
        // The tab the App before zoomed for want of room, on this server.
        if let Some((_, zoomed)) = self.one_pane_zoomed.take().filter(|(server, _)| *server == attached.server_id) {
            app.keep_one_pane_zoomed(zoomed);
        }
        app.set_wants_repos(self.repos_wanted);
        app.fetch_tree();
        app.hide_status();
        app.refresh_layout();
        self.layout_polled = Instant::now();
        app.resize();
        app.request_frame();
        self.notify.on_log(format!(
            "attached to pane {} in tab {} on {} ({cols}x{rows}), server {}",
            attached.pane_id, attached.tab_id, attached.server_version, attached.server_id
        ));
        self.app = Some(app);
        self.resume_chat();
        if self.target.is_none() || self.terminal_covered {
            self.finish_idle_uploads();
        }
        self.begin_view_connection();
        self.redial_at = None;
        self.redial_tries = 0;
        self.redial_wait = REDIAL_FIRST;
        self.conn = Conn::Ready;
        self.set_status(&format!("pane {} · {}", attached.pane_id, attached.title));
    }

    // ----- surface -----

    fn attach(&mut self, layer: usize, width: u32, height: u32, scale: f64) -> Result<u64> {
        if self.target.is_some() {
            anyhow::bail!("a surface is already attached; detach it first");
        }
        let surface = self.surface_from_layer(layer)?;
        match (&self.app, &mut self.gpu) {
            (Some(app), _) => {
                app.with_gpu(|g| g.attach_surface(surface, width, height))?;
                if self.platform.shown() && !self.terminal_covered {
                    app.fit_mobile_atlases(true, MOBILE_ATLAS_SIDE);
                }
            }
            (None, Some(gpu)) => gpu.attach_surface(surface, width, height)?,
            (None, None) => {
                let gpu = futures::executor::block_on(Gpu::for_viewport(
                    gpu_instance(),
                    Some(surface),
                    width,
                    height,
                ))?;
                let info = gpu.adapter_info.name.clone();
                self.gpu = Some(gpu);
                self.notify.on_log(format!("gpu ready: {info}"));
            }
        }
        self.platform.set_viewport(width, height, scale);
        self.gpu_poll_at = None;
        let generation = self.next_generation;
        self.next_generation += 1;
        self.target = Some(Target {
            generation,
            layer,
            width,
            height,
            scale,
        });
        self.stats.attaches += 1;
        self.stats.generation = generation;
        self.stats.width = width;
        self.stats.height = height;
        self.stats.scale = scale;
        self.notify.on_log(format!(
            "attached generation {generation}: {width}x{height} @{scale}"
        ));
        if let Some(app) = self.app.clone() {
            app.resize();
            app.request_frame();
        } else if matches!(self.conn, Conn::Attaching) && self.link.is_some() {
            // The transport was up before the surface: a fast loopback
            // dial beats the first layout. The attach waited for this.
            self.start_attach();
        } else {
            self.request_frame();
        }
        Ok(generation)
    }

    #[cfg(target_vendor = "apple")]
    fn surface_from_layer(&self, layer: usize) -> Result<wgpu::Surface<'static>> {
        if layer == 0 {
            anyhow::bail!("null layer");
        }
        // SAFETY: the shell passes an unretained CAMetalLayer pointer and
        // guarantees the layer outlives the surface: it calls
        // `detach_surface` -- which drops this surface before returning --
        // ahead of releasing the layer.
        unsafe {
            gpu_instance()
                .create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CoreAnimationLayer(
                    layer as *mut std::ffi::c_void,
                ))
        }
        .context("creating the Metal surface")
    }

    /// `layer` is an `ANativeWindow*` the shell took from its Surface
    /// (`NativeWindow.fromSurface`), which it keeps alive until after
    /// `detach_surface`.
    #[cfg(target_os = "android")]
    fn surface_from_layer(&self, layer: usize) -> Result<wgpu::Surface<'static>> {
        use raw_window_handle::{AndroidDisplayHandle, AndroidNdkWindowHandle, RawDisplayHandle, RawWindowHandle};
        let Some(window) = std::ptr::NonNull::new(layer as *mut std::ffi::c_void) else {
            anyhow::bail!("null window");
        };
        // SAFETY: the shell guarantees the window outlives the surface,
        // dropping it only after `detach_surface` returned.
        unsafe {
            gpu_instance().create_surface_unsafe(wgpu::SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: RawDisplayHandle::Android(AndroidDisplayHandle::new()),
                raw_window_handle: RawWindowHandle::AndroidNdk(AndroidNdkWindowHandle::new(window)),
            })
        }
        .context("creating the Vulkan surface")
    }

    #[cfg(not(any(target_vendor = "apple", target_os = "android")))]
    fn surface_from_layer(&self, _layer: usize) -> Result<wgpu::Surface<'static>> {
        anyhow::bail!("no surface source on this platform yet")
    }

    fn resize(&mut self, generation: u64, width: u32, height: u32, scale: f64) {
        let Some(target) = self.target.as_mut() else {
            return;
        };
        if target.generation != generation {
            self.notify.on_log(format!(
                "resize for stale generation {generation} ignored (current {})",
                target.generation
            ));
            return;
        }
        let (width, height) = (width.max(1), height.max(1));
        if (width, height, scale) == (target.width, target.height, target.scale) {
            return;
        }
        target.width = width;
        target.height = height;
        target.scale = scale;
        self.platform.set_viewport(width, height, scale);
        self.stats.resizes += 1;
        self.stats.width = width;
        self.stats.height = height;
        self.stats.scale = scale;
        if let Some(app) = self.app.clone() {
            // The App paints at the new size before it returns.
            app.resize();
            self.note_drawn();
        } else if let Some(gpu) = self.gpu.as_mut() {
            gpu.resize(width, height);
            self.request_frame();
        }
    }

    /// A frame of the target's size was just handed to the surface.
    fn note_drawn(&self) {
        if let Some(target) = &self.target {
            let size = u64::from(target.width) << 32 | u64::from(target.height);
            self.drawn.store(size, Ordering::Release);
        }
    }

    fn detach(&mut self, generation: u64) {
        match self.target.take() {
            Some(target) if target.generation == generation => {
                self.drawn.store(0, Ordering::Release);
                if let Some(app) = &self.app {
                    app.detach_surface();
                } else if let Some(gpu) = self.gpu.as_mut() {
                    gpu.detach_surface();
                }
                if self.app.is_none() && self.link.is_none() {
                    self.gpu = None;
                }
                self.finish_idle_uploads();
                self.stats.detaches += 1;
                self.notify
                    .on_log(format!("detached generation {generation}"));
            }
            Some(target) => {
                let current = target.generation;
                self.target = Some(target);
                self.notify.on_log(format!(
                    "detach for stale generation {generation} ignored (current {current})"
                ));
            }
            None => self
                .notify
                .on_log(format!("detach {generation}: nothing attached")),
        }
    }

    fn finish_idle_uploads(&mut self) {
        let submit = |gpu: &mut Gpu| { gpu.queue.submit([]); };
        if let Some(app) = &self.app {
            app.with_gpu(submit);
        } else if let Some(gpu) = &mut self.gpu {
            submit(gpu);
        } else {
            return;
        }
        self.gpu_poll_at = Some(Instant::now());
        self.poll_idle_gpu();
    }

    fn poll_idle_gpu(&mut self) {
        if !self.gpu_poll_at.is_some_and(|at| Instant::now() >= at) { return; }
        let busy = |gpu: &mut Gpu| gpu.device.poll(wgpu::PollType::Poll)
            .is_ok_and(|status| !status.is_queue_empty());
        let pending = if let Some(app) = &self.app {
            app.with_gpu(busy)
        } else {
            self.gpu.as_mut().is_some_and(busy)
        };
        self.gpu_poll_at = pending.then(|| Instant::now() + Duration::from_millis(32));
    }

    // ----- frames -----

    fn render(&mut self) {
        let started = Instant::now();
        if self.app.is_some() {
            if self.platform.run_frame() && !self.terminal_covered {
                self.stats.frames += 1;
                crate::performance::record(&crate::performance::FRAMES, 1);
                self.stats.last_frame_us = started.elapsed().as_micros();
                // Output changes the rows without changing a view.
                self.screen_dirty = true;
                self.note_drawn();
            }
            return;
        }
        // No App yet: a bare ground, so the surface path can be seen
        // working without drawing anything that looks like content.
        self.platform.run_frame();
        if self.terminal_covered { return; }
        let (Some(_), Some(gpu)) = (self.target.as_ref(), self.gpu.as_mut()) else {
            return;
        };
        if let Err(err) = gpu.draw_batches(&[], [0.07, 0.07, 0.09, 1.0], 0) {
            self.fail(format!("render: {err:#}"));
            return;
        }
        self.note_drawn();
        self.stats.frames += 1;
        crate::performance::record(&crate::performance::FRAMES, 1);
        self.stats.last_frame_us = started.elapsed().as_micros();
    }

    fn stats_json(&self) -> String {
        let s = &self.stats;
        let layout = self
            .app
            .as_ref()
            .map(|a| a.layout_view())
            .unwrap_or_else(|| "null".into());
        let (image_texture_bytes, image_decoded_bytes) = self.app.as_ref()
            .map_or((0, 0), |app| app.image_cache_bytes());
        // The App's own grid is in its layout JSON as "canvas":[cols,rows].
        let grid = layout
            .split("\"canvas\":[")
            .nth(1)
            .and_then(|rest| rest.split(']').next())
            .map(|cr| cr.replace(',', "x"))
            .unwrap_or_default();
        format!(
            "{{\"attached\":{},\"generation\":{},\"size\":\"{}x{}@{}\",\"attaches\":{},\"detaches\":{},\"resizes\":{},\"frames\":{},\"frames_requested\":{},\"last_frame_us\":{},\"phase\":{},\"animating\":{},\"errors\":{},\"last_error\":{:?},\"conn\":{:?},\"grid\":{:?},\"bytes_in\":{},\"inputs_sent\":{},\"composing\":{},\"cached_chats\":{},\"glyph_atlas_side\":{},\"image_texture_bytes\":{},\"image_decoded_bytes\":{},\"layout\":{}}}",
            self.target.is_some(),
            s.generation,
            s.width,
            s.height,
            s.scale,
            s.attaches,
            s.detaches,
            s.resizes,
            s.frames,
            s.frames_requested,
            s.last_frame_us,
            s.phase,
            self.animating,
            s.errors,
            s.last_error,
            format!("{:?}", self.conn),
            grid,
            s.bytes_in,
            s.inputs_sent,
            self.composing,
            self.chats_kept.len(),
            self.app.as_ref().map_or(0, |app| app.glyph_atlas_side()),
            image_texture_bytes,
            image_decoded_bytes,
            layout,
        )
    }
}

/// The most notifications held between two looks (`report_notices`).
const NOTICES_KEPT: usize = 16;

/// How long a pane's program has to stay off saying the same words for
/// them to be told again (`report_notices`).
const NOTICE_REPEAT_QUIET: Duration = Duration::from_secs(60);

/// The least time between two of the bell's rings: a binary `cat` carries
/// thousands of bells, each a call to the shell and a buzz.
const BELL_GAP: Duration = Duration::from_millis(500);

/// Whether `pane`'s program said `said` already, with no more than
/// `NOTICE_REPEAT_QUIET` between each time: a loop that says "still
/// building" every few seconds is one banner, one buzz, until it has been
/// quiet a while. Remembered either way.
fn notice_repeats(
    said_before: &mut std::collections::HashMap<usize, (String, Instant)>,
    pane: usize,
    said: String,
    now: Instant,
) -> bool {
    let again = said_before
        .get(&pane)
        .is_some_and(|(before, at)| *before == said && now.duration_since(*at) < NOTICE_REPEAT_QUIET);
    said_before.insert(pane, (said, now));
    again
}

/// A program's words for a notification, as one line a banner can hold:
/// its control characters spaces, its runs of space one, and no more than
/// a few lines' worth.
fn notice_text(text: &str) -> String {
    const MOST: usize = 400;
    let mut out = String::new();
    for word in text.split(|c: char| c.is_whitespace() || c.is_control()) {
        if word.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
        if out.chars().count() > MOST {
            let cut: String = out.chars().take(MOST - 1).collect();
            return cut + "…";
        }
    }
    out
}

/// The fonts the terminal is drawn in, from their files: the fallback list
/// in the order given, and each face's bold and italic files, known by
/// their names -- `JetBrainsMono-Bold.ttf` is the bold of
/// `JetBrainsMono-Regular.ttf`. A style whose family has no regular face
/// here is left out; a style missing is made from the regular face.
fn load_fonts(paths: &[String]) -> Result<FontSet> {
    let mut faces = Vec::new();
    let mut families = Vec::new();
    let mut styled = Vec::new();
    for path in paths {
        let bytes = std::fs::read(path).with_context(|| format!("reading the font {path}"))?;
        let name = std::path::Path::new(path)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("font")
            .to_string();
        let face = Face::new(&name, bytes, 0).with_context(|| name.clone())?;
        let (family, style) = font_style(&name);
        let family = family.to_string();
        if style == Style::Regular {
            families.push(family);
            faces.push(face);
        } else {
            styled.push((family, style, face));
        }
    }
    anyhow::ensure!(!faces.is_empty(), "no fonts given");
    let styles = styled
        .into_iter()
        .filter_map(|(family, style, face)| {
            let at = families.iter().position(|f| *f == family);
            if at.is_none() {
                log::warn!("font {}: no regular face of its family", face.name());
            }
            Some((at?, style, face))
        })
        .collect();
    FontSet::with_styles(faces, styles)
}

/// A font file's family and style, from its name.
fn font_style(stem: &str) -> (&str, Style) {
    for (suffix, style) in [
        ("-BoldItalic", Style::BoldItalic),
        ("-Bold", Style::Bold),
        ("-Italic", Style::Italic),
        ("-Regular", Style::Regular),
    ] {
        if let Some(family) = stem.strip_suffix(suffix) {
            return (family, style);
        }
    }
    (stem, Style::Regular)
}

fn json<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value)
        .unwrap_or_else(|err| format!("{{\"error\":{:?}}}", err.to_string()))
}


/// What the phone says when the host's ThinkTerm is another release, on
/// the first connection and on a reconnect (`MobilePlatform`). The two
/// speak one protocol version only, so one of them has to move to the
/// other's release; the numbers only go up, so they say which. An iPhone
/// gets the app from TestFlight. The apps offer to update a host by the
/// words that it "runs an older ThinkTerm": not said of a Windows computer,
/// which has an installer of its own.
pub(crate) fn mismatch_text(mismatch: &ProtocolMismatch, windows: bool) -> String {
    let host = &mismatch.server_version;
    if mismatch.theirs > mismatch.ours {
        let update = if cfg!(target_os = "ios") {
            "Update the app in TestFlight to the same release"
        } else {
            "Update the app to the same release"
        };
        format!("the host runs a newer ThinkTerm ({host}) than this app. {update}.")
    } else if windows {
        format!("ThinkTerm on the host is an older version ({host}) than this app's.")
    } else {
        format!(
            "the host runs an older ThinkTerm ({host}) than this app. Update ThinkTerm on the host to the app's release."
        )
    }
}

/// Two numbers from the install's id (FNV-1a over it, twice), for the
/// client identity's epoch and id fields.
fn stable_identity(device_id: &str) -> (u64, usize) {
    fn fnv(bytes: &[u8], seed: u64) -> u64 {
        let mut h = seed ^ 0xcbf2_9ce4_8422_2325;
        for b in bytes {
            h ^= *b as u64;
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        h
    }
    let epoch = fnv(device_id.as_bytes(), 0) & 0xffff_ffff;
    let id = (fnv(device_id.as_bytes(), 0x9e37_79b9_7f4a_7c15) & 0x7fff_ffff) as usize;
    (epoch, id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use codec::Pdu;

    #[test]
    fn a_notice_is_one_line_of_reasonable_length() {
        assert_eq!(notice_text("  Build\tdone\r\n in 3 s \u{7}"), "Build done in 3 s");
        assert_eq!(notice_text("\u{1b}[31m"), "[31m", "escapes are not run, only said");
        let long = notice_text(&"word ".repeat(200));
        assert_eq!(long.chars().count(), 400);
        assert!(long.ends_with('…'));
        assert_eq!(notice_text(""), "");
    }

    #[test]
    fn font_files_are_sorted_into_faces_and_their_styles() {
        assert_eq!(font_style("JetBrainsMono-BoldItalic"), ("JetBrainsMono", Style::BoldItalic));
        assert_eq!(font_style("JetBrainsMono-Bold"), ("JetBrainsMono", Style::Bold));
        assert_eq!(font_style("JetBrainsMono-Italic"), ("JetBrainsMono", Style::Italic));
        assert_eq!(font_style("FiraCode-Regular"), ("FiraCode", Style::Regular));
        assert_eq!(font_style("mono"), ("mono", Style::Regular));
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../assets/fonts/");
        let names = [
            "JetBrainsMono-Regular",
            "SymbolsNerdFontMono-Regular",
            "JetBrainsMono-Bold",
            "JetBrainsMono-Italic",
            "JetBrainsMono-BoldItalic",
        ];
        let set = load_fonts(&names.map(|name| format!("{dir}{name}.ttf"))).unwrap();
        let loaded: Vec<_> = set.faces().iter().map(|f| f.name().to_string()).collect();
        // The list as given, then each face's three styles in turn: the
        // files where there are some, made ones for the symbols.
        assert_eq!(&loaded[..5], &names);
        assert_eq!(loaded.len(), 2 + 2 * 3);
        assert!(loaded[5..].iter().all(|n| n.starts_with("SymbolsNerdFontMono-Regular (")));
        // A style alone is not a face.
        assert!(load_fonts(&[format!("{dir}JetBrainsMono-Bold.ttf")]).is_err());
    }

    /// Says nothing, and counts `on_change`.
    struct QuietNotify {
        changes: Arc<std::sync::atomic::AtomicUsize>,
        publications: Option<Sender<(String, String)>>,
    }

    impl Notify for QuietNotify {
        fn on_frame_needed(&self) {}
        fn on_status(&self, _: String) {}
        fn on_log(&self, _: String) {}
        fn on_title(&self, _: String) {}
        fn on_change(&self) {
            self.changes.fetch_add(1, Ordering::Relaxed);
        }
        fn on_clipboard(&self, _: String) {}
        fn on_focus_input(&self) {}
        fn on_ime_anchor(&self, _: f64, _: f64, _: f64, _: f64) {}
        fn on_host_key_required(&self, _: String, _: String, _: bool, _: String) {}
        fn on_host_key_changed(&self, _: String, _: String, _: String, _: bool) {}
        fn on_published(&self, key: String, value: String) {
            if let Some(sent) = &self.publications {
                sent.send((key, value)).unwrap();
            }
        }
        fn on_bell(&self) {}
        fn on_preview(&self, _: u32, _: String) {}
    }

    fn state() -> State {
        state_with(&Arc::default(), true)
    }

    fn chat_link(state: &mut State) -> tokio::sync::mpsc::UnboundedReceiver<crate::ssh::Out> {
        let (link, wire) = crate::link::test_link_open();
        link.lease_mut().server_id = Some("server-a".into());
        state.link = Some(link);
        wire
    }

    fn state_with(changes: &Arc<std::sync::atomic::AtomicUsize>, views_read: bool) -> State {
        let (tx, _) = std::sync::mpsc::channel();
        State::new(
            tx,
            Box::new(QuietNotify { changes: Arc::clone(changes), publications: None }),
            Arc::new(Mutex::new(Published::default())),
            Arc::new(AtomicBool::new(views_read)),
            Arc::new(icons::Shown::new(icons::catalog())),
            Arc::new(AtomicU64::new(0)),
        )
    }

    #[test]
    fn a_hidden_monitor_wakes_the_idle_core_to_stop_sampling() {
        let mut state = state();
        state.platform.set_shown(false);
        state.handle(Cmd::MonitorStart(5));
        let left = Instant::now();
        state.handle(Cmd::MonitorLeave);
        let due = state.monitor.deadline().unwrap();
        assert!(due >= left + Duration::from_secs(60));
        assert!(due <= Instant::now() + Duration::from_secs(60));
        assert_eq!(state.wait(due - Duration::from_secs(1)), Duration::from_secs(1));
        assert_eq!(state.wait(due), Duration::ZERO);
        state.handle(Cmd::MonitorStart(5));
        assert!(state.wait(due) > Duration::ZERO);
    }

    #[test]
    fn a_protocol_mismatch_says_which_side_to_update() {
        let mismatch = |theirs| ProtocolMismatch {
            ours: 89,
            theirs,
            server_version: "0.5.2".into(),
        };
        let newer = mismatch_text(&mismatch(90), false);
        assert_eq!(newer, mismatch_text(&mismatch(90), true));
        assert!(newer.contains("newer ThinkTerm (0.5.2)"), "{newer}");
        assert!(newer.contains("Update the app"), "{newer}");
        let older = mismatch_text(&mismatch(88), false);
        assert!(older.contains("runs an older ThinkTerm (0.5.2)"), "{older}");
        assert!(older.contains("on the host"), "{older}");
        // A Windows computer is updated there: no word the apps take for an
        // offer to do it from here, but the ones they know it by.
        let there = mismatch_text(&mismatch(88), true);
        assert!(
            there.contains("ThinkTerm on the host is an older version (0.5.2)"),
            "{there}"
        );
        assert!(
            !there.to_lowercase().contains("runs an older thinkterm"),
            "{there}"
        );

        // Through anyhow, as the handshake returns it.
        let err: anyhow::Error = mismatch(90).into();
        let err = err.context("attach");
        assert!(err.downcast_ref::<ProtocolMismatch>().is_some());
    }

    #[test]
    fn a_chat_does_not_wake_for_identical_views_on_the_same_connection() {
        let changes = Arc::default();
        let mut state = state_with(&changes, true);
        state.handle(Cmd::SetTerminalCovered(true));
        let publish = |state: &mut State| {
            state.views_made = Instant::now() - VIEWS_EVERY;
            state.views_dirty.set(true);
            state.publish_views();
            state.published.lock().unwrap().views.revision
        };
        assert_eq!(publish(&mut state), 1);
        for _ in 0..30 {
            assert_eq!(publish(&mut state), 1);
        }
        assert_eq!(changes.load(Ordering::Relaxed), 1);
        state.published.lock().unwrap().views.status = "old".into();
        assert_eq!(publish(&mut state), 2);
        state.published.lock().unwrap().view_icons = Some(u64::MAX);
        assert_eq!(publish(&mut state), 3);
        state.begin_view_connection();
        assert_eq!(publish(&mut state), 5, "a new connection always publishes");
        state.handle(Cmd::SetTerminalCovered(false));
        assert_eq!(publish(&mut state), 6, "a visible terminal still follows its selection");
    }

    #[test]
    fn views_go_out_once_a_frame_and_only_after_a_change() {
        let changes = Arc::default();
        let mut state = state_with(&changes, true);
        state.views_dirty.set(false);
        state.views_made = Instant::now() - VIEWS_EVERY;
        state.publish_views();
        assert_eq!(state.published.lock().unwrap().views.revision, 0, "nothing changed");

        state.views_dirty.set(true);
        state.views_made = Instant::now();
        state.publish_views();
        assert_eq!(state.published.lock().unwrap().views.revision, 0, "a frame has not passed");

        state.views_made = Instant::now() - VIEWS_EVERY;
        state.publish_views();
        let views = state.published.lock().unwrap().views.clone();
        assert_eq!(views.revision, 1);
        assert_eq!(views.tabs, "null", "no App, no views");
        assert!(!state.views_dirty.get());
        assert_eq!(changes.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_new_connection_retires_off_screen_listings_before_the_next_frame() {
        let mut state = state();
        state.platform.set_shown(false);
        state.begin_view_connection();
        let previous = {
            let mut published = state.published.lock().unwrap();
            published.views.agents = "old listing".into();
            published.views.clone()
        };
        // A transparent reattach, with no change of link serial.
        state.begin_view_connection();
        let waiting = state.published.lock().unwrap().views.clone();
        assert!(waiting.connection > previous.connection);
        assert!(waiting.revision > previous.revision);
        assert_eq!(waiting.agents, "null");
        state.handle(Cmd::ListViews(true, None));
        state.views_made = Instant::now() - VIEWS_EVERY;
        state.publish_views();
        let fresh = state.published.lock().unwrap().views.clone();
        assert!(fresh.revision > waiting.revision);
        assert_eq!(fresh.connection, waiting.connection);
    }

    #[test]
    fn views_wait_while_the_terminal_is_off_screen() {
        let changes = Arc::default();
        let mut state = state_with(&changes, true);
        state.platform.set_shown(false);
        state.views_dirty.set(true);
        state.views_made = Instant::now() - VIEWS_EVERY;
        state.publish_views();
        assert_eq!(state.published.lock().unwrap().views.revision, 0, "none made off screen");
        assert!(state.views_dirty.get(), "the change waits");
        assert!(state.wait(Instant::now()) >= Duration::from_secs(60), "and the loop sleeps meanwhile");

        state.platform.set_shown(true);
        assert_eq!(state.wait(Instant::now()), Duration::ZERO, "owed once it is back");
        state.publish_views();
        assert_eq!(state.published.lock().unwrap().views.revision, 1, "made once it is back");
    }

    #[test]
    fn a_list_of_its_threads_keeps_the_views_current_off_screen() {
        let changes = Arc::default();
        let mut state = state_with(&changes, true);
        state.platform.set_shown(false);
        state.views_dirty.set(false);
        state.handle(Cmd::ListViews(true, None));
        assert!(state.views_dirty.get(), "what changed unseen is made as the list comes up");
        state.views_made = Instant::now() - VIEWS_EVERY;
        assert_eq!(state.wait(Instant::now()), Duration::ZERO);
        state.publish_views();
        assert_eq!(state.published.lock().unwrap().views.revision, 1, "made with the terminal off screen");
        // The rows are the terminal's: none are made for a list.
        state.screen_wanted = true;
        state.screen_dirty = true;
        state.publish_views();
        assert!(!state.screen_dirty);
        assert_eq!(state.published.lock().unwrap().screen_revision, 0);

        state.handle(Cmd::ListViews(false, None));
        state.views_dirty.set(true);
        state.views_made = Instant::now() - VIEWS_EVERY;
        state.publish_views();
        assert_eq!(state.published.lock().unwrap().views.revision, 1, "and wait again once the list is gone");
    }

    #[test]
    fn layout_poll_follows_the_visible_screen() {
        let mut state = state();
        let now = Instant::now();
        assert_eq!(state.next_layout_poll(), None);
        state.conn = Conn::Ready;
        state.layout_polled = now;
        assert_eq!(state.next_layout_poll(), Some(now + Duration::from_secs(5)));
        state.handle(Cmd::SetShown(false));
        assert_eq!(state.next_layout_poll(), None);
        state.handle(Cmd::ListViews(true, None));
        let listed_at = state.layout_polled;
        assert!(listed_at >= now);
        assert_eq!(state.next_layout_poll(), Some(listed_at + Duration::from_secs(30)));
        state.handle(Cmd::ListViews(true, None));
        assert_eq!(state.layout_polled, listed_at, "another reader doesn't start another query");
        state.link_down = true;
        assert_eq!(state.next_layout_poll(), None);
        state.link_down = false;
        state.handle(Cmd::SetShown(true));
        assert_eq!(state.next_layout_poll(), Some(state.layout_polled + Duration::from_secs(5)));
    }

    #[test]
    fn an_unlisted_session_wakes_to_expire_its_chat_and_channel() {
        let mut state = state();
        state.platform.set_shown(false);
        let left = Instant::now();
        state.chats_kept.push(KeptChat {
            pane: 3, agent: "pi".into(), server: None, left, model: ChatModel::new(3, "pi"),
            channel: Some((1, left)),
        });
        assert_eq!(state.wait(left), CHANNEL_KEPT_FOR);
        assert_eq!(state.wait(left + CHANNEL_KEPT_FOR), Duration::ZERO);
        state.forget_kept_channels();
        assert_eq!(state.wait(left), CHAT_KEPT_FOR);
        assert_eq!(state.wait(left + CHAT_KEPT_FOR), Duration::ZERO);
    }

    #[test]
    fn claude_sends_words_held_during_discovery_once_after_history() {
        use crate::ssh::Out;
        use thinkterm_agent_chat::Ev;
        let mut state = state();
        let mut wire = chat_link(&mut state);
        state.chat_cmd(ChatCmd::Open { pane: 9, agent: "claude".into(), subscription: Some(1) });
        let generation = state.chat.as_ref().unwrap().generation;
        let event = |state: &mut State, ev: Ev| {
            let line = serde_json::to_string(&ev).unwrap();
            state.on_net(state.link_serial, 0, Net::ChatLine { generation, line });
        };
        state.chat_submit("early".into(), 1, None, "hello".into(), vec![]);
        event(&mut state, Ev::ClaudeState { binding: "claude:one:".into(), session_key: "claude:one".into() });
        event(&mut state, Ev::Hello { protocol: 3, agent: "claude".into(), title: None, guessed: false });
        while let Ok(message) = wire.try_recv() {
            assert!(!matches!(message, Out::ChatLine { .. }));
        }
        for _ in 0..2 {
            event(&mut state, Ev::History { items: vec![], more: false, reset: true });
        }
        let Out::ChatLine { line, .. } = wire.try_recv().unwrap() else { panic!("no send") };
        assert!(matches!(serde_json::from_str::<ChatOp>(&line).unwrap(),
            ChatOp::Send { binding: Some(b), text, client_id: Some(_), .. } if b == "claude:one:" && text == "hello"));
        assert!(wire.try_recv().is_err());
    }

    #[test]
    fn claude_uses_the_phones_binding_and_does_not_retarget_held_sends() {
        use crate::ssh::Out;
        use thinkterm_agent_chat::Ev;
        let mut state = state();
        let mut wire = chat_link(&mut state);
        state.chat_cmd(ChatCmd::Open { pane: 9, agent: "claude".into(), subscription: Some(1) });
        let context = |id: &str| Ev::ClaudeState { binding: id.into(), session_key: "claude:one".into() };
        let model = &mut state.chat.as_mut().unwrap().model;
        model.apply(context("seen"));
        model.apply(Ev::Hello { protocol: 3, agent: "claude".into(), title: None, guessed: false });
        model.apply(Ev::History { items: vec![], more: false, reset: true });
        state.chat_submit("send".into(), 1, Some("seen".into()), "hello".into(), vec![]);
        assert!(state.pending_submission.is_none());
        state.handle(Cmd::ChatAction(Some("seen".into()), ChatCmd::SetModel { model: "opus".into(), effort: None }));
        state.chat.as_mut().unwrap().model.lost();
        state.chat_submit("held".into(), 1, Some("seen".into()), "wait".into(), vec![]);
        let model = &mut state.chat.as_mut().unwrap().model;
        model.apply(context("denied"));
        model.apply(Ev::Hello { protocol: 3, agent: "claude".into(), title: None, guessed: false });
        model.apply(Ev::History { items: vec![], more: false, reset: true });
        state.chat_send_held();
        state.chat_submit("stale".into(), 1, Some("seen".into()), "stale".into(), vec![]);
        let mut sent = Vec::new();
        while let Ok(message) = wire.try_recv() {
            if let Out::ChatLine { line, .. } = message {
                sent.push(serde_json::from_str::<ChatOp>(&line).unwrap());
            }
        }
        assert!(matches!(&sent[..], [
            ChatOp::Send { binding: Some(a), client_id: Some(_), .. },
            ChatOp::SetModel { binding: Some(b), .. },
        ] if a == "seen" && a == b));
    }

    #[test]
    fn claude_sends_the_caption_shown_for_a_bare_attachment_and_keeps_paths_literal() {
        use crate::ssh::Out;
        use thinkterm_agent_chat::{Attachment, Ev};
        let mut state = state();
        let mut wire = chat_link(&mut state);
        state.chat_cmd(ChatCmd::Open { pane: 9, agent: "claude".into(), subscription: Some(1) });
        state.chat.as_mut().unwrap().model.apply(Ev::Hello {
            protocol: 3, agent: "claude".into(), title: None, guessed: false,
        });
        let path = "/h/ThinkTerm_Uploads/a.png";
        state.chat_cmd(ChatCmd::Send {
            text: String::new(),
            attachments: vec![Attachment {
                name: "a.png".into(), image: true, path: Some(path.into()), thumb: None,
            }],
        });
        state.chat_cmd(ChatCmd::Send { text: "/usr/bin/x is missing".into(), attachments: vec![] });
        let mut sent = Vec::new();
        while let Ok(message) = wire.try_recv() {
            if let Out::ChatLine { line, .. } = message {
                sent.push(serde_json::from_str::<serde_json::Value>(&line).unwrap());
            }
        }
        assert_eq!(sent.len(), 2);
        let caption = sent[0]["text"].as_str().unwrap();
        assert!(!caption.trim().is_empty());
        assert_eq!(sent[0]["attachments"][0]["path"], path);
        assert_eq!(sent[0]["client_id"], "outgoing-1");
        assert_eq!(sent[1]["client_id"], "outgoing-2");
        assert_eq!(sent[1]["text"], "/usr/bin/x is missing");
        let view = state.chat.as_ref().unwrap().model.view();
        assert!(view.rows.iter().any(|row| {
            matches!(row, thinkterm_agent_chat::view::Row::User { text, attachments, .. }
                if text == caption && attachments.len() == 1)
        }));
    }

    #[test]
    fn soul_uses_the_binding_shown_by_the_shell_and_revalidates_on_reopen() {
        use crate::ssh::Out;
        use thinkterm_agent_chat::Ev;
        let mut state = state();
        let mut wire = chat_link(&mut state);
        let open = || ChatCmd::Open { pane: 9, agent: "soul".into(), subscription: Some(1) };
        state.chat_cmd(open());
        let bind = |state: &mut State, id: &str| {
            let model = &mut state.chat.as_mut().unwrap().model;
            model.apply(Ev::Binding { id: id.into(), session_key: Some(id.into()) });
            model.apply(Ev::Hello { protocol: 3, agent: "soul".into(), title: None, guessed: false });
        };
        let (published, publications) = std::sync::mpsc::channel();
        state.notify = Arc::new(QuietNotify { changes: Arc::default(), publications: Some(published) });
        bind(&mut state, "A");
        bind(&mut state, "B");
        let send = |state: &mut State, id: &str| {
            state.handle(Cmd::ChatSubmit {
                request: id.into(), subscription: 1, binding: Some(id.into()), text: id.into(), attachments: vec![],
            });
        };
        send(&mut state, "A");
        send(&mut state, "B");
        let mut sent = Vec::new();
        while let Ok(message) = wire.try_recv() {
            if let Out::ChatLine { line, .. } = message {
                sent.push(serde_json::from_str::<serde_json::Value>(&line).unwrap());
            }
        }
        assert_eq!(sent, [serde_json::json!({"binding":"B","request":"B","op":"send","text":"B"})]);
        let receipts = || publications.try_iter().filter(|(key, _)| key == "chat_submission")
            .map(|(_, value)| serde_json::from_str::<serde_json::Value>(&value).unwrap()).collect::<Vec<_>>();
        assert_eq!(receipts(), [serde_json::json!({"request":"A","accepted":false})]);
        let generation = state.chat.as_ref().unwrap().generation;
        let receipt = |state: &mut State, id: &str| {
            state.on_net(state.link_serial, 0, Net::ChatLine { generation, line: serde_json::json!({
                "ev":"submission","request":id,"accepted":true
            }).to_string() });
        };
        receipt(&mut state, "A");
        assert!(receipts().is_empty());
        receipt(&mut state, "B");
        assert_eq!(receipts(), [serde_json::json!({"request":"B","accepted":true})]);
        // One gone towards the host with no answer when the chat closes:
        // it may have got there, and comes back said so.
        send(&mut state, "B");
        state.chat_cmd(ChatCmd::Close);
        assert_eq!(receipts(), [serde_json::json!({"request":"B","accepted":false,"maybe_sent":true})]);
        assert!(state.chats_kept.is_empty());
        state.chat_cmd(open());
        assert!(state.chat.as_ref().unwrap().model.binding().is_none());
    }

    #[test]
    fn a_lost_chat_channel_releases_its_submission_before_the_next_send() {
        use thinkterm_agent_chat::Ev;
        let mut state = state();
        let _wire = chat_link(&mut state);
        state.chat_cmd(ChatCmd::Open { pane: 9, agent: "soul".into(), subscription: Some(1) });
        let (published, publications) = std::sync::mpsc::channel();
        state.notify = Arc::new(QuietNotify { changes: Arc::default(), publications: Some(published) });
        let deliver = |state: &mut State, serial, generation, event: Ev| {
            state.on_net(serial, 0, Net::ChatLine { generation, line: serde_json::to_string(&event).unwrap() });
        };
        let submit = |state: &mut State, id: &str| {
            let serial = state.link_serial;
            let generation = state.chat.as_ref().unwrap().generation;
            deliver(state, serial, generation, Ev::Binding { id: "session".into(), session_key: Some("session".into()) });
            deliver(state, serial, generation, Ev::Hello { protocol: 3, agent: "soul".into(), title: None, guessed: false });
            state.handle(Cmd::ChatSubmit { request: id.into(), subscription: 1, binding: Some("session".into()), text: id.into(), attachments: vec![] });
            assert_eq!(state.pending_submission.as_ref().map(|s| s.request.as_str()), Some(id));
            (serial, generation)
        };
        let receipts = || publications.try_iter().filter(|(key, _)| key == "chat_submission")
            .map(|(_, value)| serde_json::from_str::<serde_json::Value>(&value).unwrap()).collect::<Vec<_>>();
        let unanswered = |id: &str| serde_json::json!({"request":id,"accepted":false,"maybe_sent":true});
        let accepted = |id: &str| Ev::Submission { request: id.into(), accepted: true };

        let (old_serial, old_channel) = submit(&mut state, "first");
        state.handle(Cmd::Disconnect);
        assert_eq!(receipts(), [unanswered("first")]);
        let _new_wire = chat_link(&mut state);
        state.resume_chat();
        let (serial, channel) = submit(&mut state, "second");
        deliver(&mut state, old_serial, old_channel, accepted("first"));
        assert!(receipts().is_empty());

        state.chat_cut("transport closed");
        assert_eq!(receipts(), [unanswered("second")]);
        state.resume_chat();
        submit(&mut state, "third");
        deliver(&mut state, serial, channel, accepted("second"));
        assert!(receipts().is_empty());
        state.resume_chat(); // Replace the chat channel even if the SSH link stayed up.
        assert_eq!(receipts(), [unanswered("third")]);
        let (serial, channel) = submit(&mut state, "fourth");
        deliver(&mut state, serial, channel, accepted("fourth"));
        state.handle(Cmd::Disconnect);
        assert_eq!(receipts(), [serde_json::json!({"request":"fourth","accepted":true})]);
    }

    #[test]
    fn streamed_replies_coalesce_and_resync_on_the_current_subscription() {
        use serde_json::{json, Value};
        let mut state = state();
        let _commands = chat_link(&mut state);
        let (sent, publications) = std::sync::mpsc::channel();
        state.notify = Arc::new(QuietNotify { changes: Arc::default(), publications: Some(sent) });
        let receive = |key: &str| {
            let (actual, json) = publications.try_recv().expect("a publication");
            assert_eq!(actual, key);
            serde_json::from_str::<Value>(&json).unwrap()
        };
        let line = |state: &mut State, line: Value| {
            // Hold the entire batch until the test advances the publication deadline.
            state.chat_made = Instant::now() + CHAT_EVERY;
            let generation = state.chat.as_ref().unwrap().generation;
            state.on_net(state.link_serial, 0, Net::ChatLine { generation, line: line.to_string() });
        };
        let flush = |state: &mut State| {
            state.chat_made = Instant::now() - CHAT_EVERY;
            state.publish_chat_owed();
        };
        let chunk = |text: &str, partial| json!({"ev":"item","item":{"kind":"text","id":"a","text":text},"partial":partial});
        state.chat_cmd(ChatCmd::Open { pane: 3, agent: "pi".into(), subscription: Some(7) });
        assert_eq!(receive("chat_snapshot")["revision"], 1);
        line(&mut state, json!({"ev":"history","items":[{"kind":"user","id":"u","text":"question"}],"reset":true}));
        line(&mut state, json!({"ev":"state","state":"working"}));
        line(&mut state, chunk("first", true));
        line(&mut state, chunk("first word", true));
        flush(&mut state);
        let snapshot = receive("chat_snapshot");
        assert_eq!(snapshot["value"]["rows"].as_array().unwrap().len(), 2);
        let mut reconstructed = snapshot["value"].clone();
        line(&mut state, chunk("first word and", true));
        line(&mut state, chunk("first word and **more**", true));
        flush(&mut state);
        let update = receive("chat_reply");
        assert_eq!(update["subscription"], 7);
        assert_eq!(update["revision"], 3);
        assert_eq!(update["value"]["writing"], true);
        reconstructed["rows"][1] = update["value"]["row"].clone();
        let current = |s: &State| serde_json::to_value(s.chat.as_ref().unwrap().model.view()).unwrap();
        assert_eq!(reconstructed, current(&state));
        line(&mut state, chunk("finished", false));
        flush(&mut state);
        assert_eq!(receive("chat_reply")["value"]["writing"], false);
        line(&mut state, chunk("updated", true));
        line(&mut state, json!({"ev":"state","state":"idle"}));
        flush(&mut state);
        assert_eq!(receive("chat_snapshot")["value"], current(&state));
        state.chat_cmd(ChatCmd::Open { pane: 3, agent: "pi".into(), subscription: Some(8) });
        let reopened = receive("chat_snapshot");
        assert_eq!(reopened["revision"], 1);
        assert_eq!(reopened["subscription"], 8);
        state.chat_cmd(ChatCmd::Snapshot(7));
        assert!(publications.try_recv().is_err());
        state.chat_cmd(ChatCmd::Snapshot(8));
        let resync = receive("chat_snapshot");
        assert_eq!(resync["revision"], 2);
        assert_eq!(resync["value"], current(&state));
    }

    #[test]
    fn a_chat_cut_off_opens_again_by_itself_and_one_left_is_kept() {
        use thinkterm_agent_chat::{Ev, Item, Need};
        let mut state = state();
        let view = |state: &State| state.chat.as_ref().unwrap().model.view();
        // With no connection that comes back by itself: cut off, a tap away.
        state.chat_cmd(ChatCmd::Open {
            pane: 3,
            agent: "pi".into(),
            subscription: None,
        });
        assert_eq!(view(&state).state, "problem");
        let model = &mut state.chat.as_mut().unwrap().model;
        model.apply(Ev::Hello {
            protocol: 2,
            agent: "pi".into(),
            title: None,
            guessed: false,
        });
        model.apply(Ev::History {
            items: vec![Item::Text {
                id: "a".into(),
                text: "hi".into(),
            }],
            more: false,
            reset: true,
        });

        // The channel ended by itself: reconnecting, and opened again after
        // a wait that grows.
        state.chat_ended(false, "the channel closed");
        assert_eq!((view(&state).state, view(&state).rows.len()), ("connecting", 1));
        assert!(view(&state).problem.is_none());
        assert!(state.chat_redial_at.is_some());
        assert_eq!((state.chat_redial_tries, state.chat_redial_wait), (1, CHAT_REDIAL_FIRST * 2));
        // Tried enough: said so, with a way to try again.
        state.chat_redial_tries = CHAT_REDIAL_TRIES;
        state.chat_ended(false, "the channel closed");
        assert_eq!(view(&state).state, "problem");
        assert!(state.chat_redial_at.is_none());
        // What its bridge said is wrong is not tried again.
        state.chat_redial_reset();
        state.chat.as_mut().unwrap().model.apply(Ev::Error {
            need: Some(Need::NotHere),
            message: String::new(),
            can_load: false,
        });
        state.chat_ended(false, "the channel closed");
        assert!(state.chat_redial_at.is_none());

        // Left and opened again: what it held is on show at once.
        state.chat_cmd(ChatCmd::Close);
        assert_eq!(state.chats_kept.len(), 1);
        state.chat_cmd(ChatCmd::Open {
            pane: 3,
            agent: "pi".into(),
            subscription: None,
        });
        assert_eq!(view(&state).rows.len(), 1);
        assert!(state.chats_kept.is_empty());
        // Not another agent in the same pane, nor one left too long ago.
        state.chat_cmd(ChatCmd::Close);
        state.chat_cmd(ChatCmd::Open {
            pane: 3,
            agent: "claude".into(),
            subscription: None,
        });
        assert!(view(&state).rows.is_empty());
        state.chat_cmd(ChatCmd::Close);
        assert_eq!(state.chats_kept.len(), 1, "one kept for a pane: the latest");
        // (A clock that started less than that ago has no such instant.)
        if let Some(long_ago) = state.chats_kept[0].left.checked_sub(CHAT_KEPT_FOR) {
            state.chats_kept[0].left = long_ago;
            state.chat_cmd(ChatCmd::Open {
                pane: 3,
                agent: "claude".into(),
                subscription: None,
            });
            assert!(state.chats_kept.is_empty());
        }
    }

    #[test]
    fn reopening_chat_waits_for_the_mux_and_rejects_a_reused_pane_number() {
        use crate::ssh::Out;
        let mut state = state();
        let mut wire = chat_link(&mut state);
        let (sent, publications) = std::sync::mpsc::channel();
        state.notify = Arc::new(QuietNotify { changes: Arc::default(), publications: Some(sent) });
        state.chat_cmd(ChatCmd::Open { pane: 9, agent: "pi".into(), subscription: Some(4) });
        let original = state.chat.as_ref().unwrap().generation;
        assert_eq!(state.chat.as_ref().unwrap().server.as_deref(), Some("server-a"));

        state.conn = Conn::Attaching;
        state.on_net(
            state.link_serial,
            0,
            Net::Connected {
                via: None,
                quic: None,
                windows: false,
            },
        );
        state.chat_cmd(ChatCmd::Retry);
        assert_eq!(state.chat.as_ref().unwrap().generation, original);
        state.conn = Conn::Ready;
        state.resume_chat();
        assert!(state.chat.as_ref().unwrap().generation > original);

        while wire.try_recv().is_ok() {}
        state.link.as_ref().unwrap().lease_mut().server_id = Some("server-b".into());
        state.resume_chat();
        assert!(state.chat.is_none());
        assert!(publications.try_iter().any(|(key, value)| key == "chat_closed" && value == "4"));
        assert!(!std::iter::from_fn(|| wire.try_recv().ok()).any(|out| matches!(out, Out::ChatOpen { .. })));
    }

    #[test]
    fn switching_chat_refreshes_sidebar_selection_without_a_terminal_event() {
        let mut state = state();
        for pane in [3, 4] {
            state.views_dirty.set(false);
            state.chat_cmd(ChatCmd::Open { pane, agent: "pi".into(), subscription: Some(pane.into()) });
            assert!(state.views_dirty.get());
            assert_eq!(state.chat.as_ref().unwrap().pane, pane);
        }
        state.views_dirty.set(false);
        state.chat_cmd(ChatCmd::Close);
        assert!(state.views_dirty.get());
        assert!(state.chat.is_none());
    }

    #[test]
    fn codex_receipts_match_the_subscription_and_conversation_seen_by_the_composer() {
        use crate::ssh::Out;
        use thinkterm_agent_chat::{Attachment, Ev};
        let mut state = state();
        let mut wire = chat_link(&mut state);
        let (published, publications) = std::sync::mpsc::channel();
        state.notify = Arc::new(QuietNotify {
            changes: Arc::default(),
            publications: Some(published),
        });
        state.chat_cmd(ChatCmd::Open {
            pane: 9,
            agent: "codex".into(),
            subscription: Some(7),
        });
        let generation = state.chat.as_ref().unwrap().generation;
        let deliver = |state: &mut State, event: Ev| {
            state.on_net(
                state.link_serial,
                0,
                Net::ChatLine {
                    generation,
                    line: serde_json::to_string(&event).unwrap(),
                },
            );
        };
        let submit =
            |state: &mut State, subscription, binding: Option<&str>, text: &str, accepted: bool| {
                state.handle(Cmd::ChatSubmit {
                    request: text.into(),
                    subscription,
                    binding: binding.map(str::to_owned),
                    text: text.into(),
                    attachments: vec![Attachment {
                        name: text.into(),
                        image: false,
                        path: Some(format!("/tmp/{text}")),
                        thumb: None,
                    }],
                });
                let receipts = publications
                    .try_iter()
                    .filter(|(key, _)| key == "chat_submission")
                    .map(|(_, value)| serde_json::from_str::<serde_json::Value>(&value).unwrap())
                    .collect::<Vec<_>>();
                assert_eq!(
                    receipts,
                    [serde_json::json!({"request":text, "accepted":accepted})]
                );
                assert!(
                    state.pending_submission.is_none(),
                    "Codex never sends a host receipt"
                );
            };
        submit(&mut state, 6, None, "other-editor", false);
        submit(&mut state, 7, None, "early", true);
        deliver(
            &mut state,
            Ev::Conversation {
                id: "codex:a".into(),
            },
        );
        submit(&mut state, 7, None, "not-yet-shown", false);
        deliver(
            &mut state,
            Ev::Hello {
                protocol: 3,
                agent: "codex".into(),
                title: None,
                guessed: false,
            },
        );
        deliver(
            &mut state,
            Ev::History {
                items: vec![],
                more: false,
                reset: true,
            },
        );
        submit(&mut state, 7, Some("codex:a"), "bound", true);
        deliver(
            &mut state,
            Ev::Conversation {
                id: "codex:b".into(),
            },
        );
        submit(&mut state, 7, Some("codex:a"), "stale", false);
        let sends: Vec<_> = std::iter::from_fn(|| wire.try_recv().ok())
            .filter_map(|op| match op {
                Out::ChatLine { line, .. } => {
                    Some(serde_json::from_str::<serde_json::Value>(&line).unwrap())
                }
                _ => None,
            })
            .collect();
        assert_eq!(sends.len(), 2);
        for (send, name) in sends.iter().zip(["early", "bound"]) {
            assert_eq!(send["binding"], "codex:a");
            assert_eq!(send["attachments"][0]["name"], name);
        }
    }

    #[test]
    fn a_guess_from_an_older_codex_bridge_cannot_receive_a_message() {
        use crate::ssh::Out;
        use thinkterm_agent_chat::Ev;
        let mut state = state();
        let mut wire = chat_link(&mut state);
        state.chat_cmd(ChatCmd::Open { pane: 9, agent: "codex".into(), subscription: Some(1) });
        let generation = state.chat.as_ref().unwrap().generation;
        let deliver = |state: &mut State, event: Ev| {
            state.on_net(state.link_serial, 0, Net::ChatLine { generation, line: serde_json::to_string(&event).unwrap() });
        };
        let send = || ChatCmd::Send { text: "draft".into(), attachments: vec![] };
        state.chat_cmd(send());
        deliver(&mut state, Ev::Conversation { id: "codex:new".into() });
        for guessed in [true, false] {
            deliver(&mut state, Ev::Hello { protocol: 3, agent: "codex".into(), title: None, guessed });
        }
        deliver(&mut state, Ev::History { items: vec![], more: false, reset: true });
        state.handle(Cmd::ChatAction(Some("codex:new".into()), send()));
        let chat = state.chat.as_ref().unwrap();
        assert!(chat.model.has_problem());
        assert!(!chat.model.view().can_send);
        assert_eq!(chat.generation, 0);
        assert!(state.chat_redial_at.is_none());
        assert!(!std::iter::from_fn(|| wire.try_recv().ok()).any(|op| matches!(op, Out::ChatLine { .. })));
    }

    #[test]
    fn choosing_a_codex_conversation_does_not_send_a_held_draft() {
        use crate::ssh::Out;
        use thinkterm_agent_chat::{Ask, AskKind, Choice, Ev, Item};
        let mut state = state();
        let mut wire = chat_link(&mut state);
        state.chat_cmd(ChatCmd::Open { pane: 9, agent: "codex".into(), subscription: Some(1) });
        let generation = state.chat.as_ref().unwrap().generation;
        let deliver = |state: &mut State, event: Ev| {
            state.on_net(state.link_serial, 0, Net::ChatLine { generation, line: serde_json::to_string(&event).unwrap() });
        };
        let id = format!("{}1", thinkterm_agent_chat::CODEX_PICK);
        let send = |text: &str| ChatCmd::Send { text: text.into(), attachments: vec![] };
        // A previous connection also left a held message under this binding.
        let mut previous = ChatModel::new(9, "codex");
        previous.apply(Ev::Conversation { id: "codex:a".into() });
        previous.sending("continue", &[]).unwrap();
        let key = (state.chat_server(), 9, "codex".into(), Some("codex:a".into()));
        state.pending_sends.insert(key, previous.into_pending_sends().unwrap());
        state.chat_cmd(send("early"));
        deliver(&mut state, Ev::Ask { ask: Ask {
            id: id.clone(), kind: AskKind::Question, network_access: false, cancel_turn: false,
            body: String::new(), reason: None, cwd: None, choices: vec![Choice::Accept], questions: vec![],
        }});
        let view = state.chat.as_ref().unwrap().model.view();
        assert!(view.ask.is_some() && !view.can_send && !view.can_attach);
        state.handle(Cmd::ChatAction(None, send("during")));
        let answer = |ask: &str, picks: Vec<String>| Cmd::ChatAction(None, ChatCmd::Answer {
            ask: ask.into(), choice: "accept".into(), answers: vec![picks.join(", ")], selections: vec![picks],
        });
        state.handle(answer("stale", vec!["a".into()]));
        state.handle(answer(&id, vec!["a".into(), "b".into()]));
        state.handle(answer(&id, vec!["a".into()]));
        deliver(&mut state, Ev::Conversation { id: "codex:a".into() });
        deliver(&mut state, Ev::Resolved { id });
        deliver(&mut state, Ev::Hello { protocol: 3, agent: "codex".into(), title: None, guessed: false });
        deliver(&mut state, Ev::History {
            items: vec![Item::User { id: "old".into(), text: "continue".into(), attachments: vec![] }],
            more: false, reset: true,
        });
        let view = state.chat.as_ref().unwrap().model.view();
        assert!(view.can_send && view.ask.is_none());
        assert_eq!(view.rows.len(), 3, "the old item and both drafts stay visible");
        assert!(state.pending_sends.is_empty());
        state.handle(Cmd::ChatAction(Some("codex:a".into()), send("confirmed")));
        let ops: Vec<_> = std::iter::from_fn(|| wire.try_recv().ok()).filter_map(|op| match op {
            Out::ChatLine { line, .. } => Some(serde_json::from_str::<ChatOp>(&line).unwrap()),
            _ => None,
        }).collect();
        assert!(matches!(ops.as_slice(), [
            ChatOp::PickCodex { ask, thread }, ChatOp::Send { binding: Some(binding), text, .. }
        ] if ask.starts_with(thinkterm_agent_chat::CODEX_PICK) && thread == "a"
            && binding == "codex:a" && text == "confirmed"));
    }

    #[test]
    fn reopening_codex_in_the_same_pane_starts_with_a_fresh_channel() {
        use crate::ssh::Out;
        use thinkterm_agent_chat::{Ev, Item};
        let mut state = state();
        let mut wire = chat_link(&mut state);
        let open = |state: &mut State, subscription| {
            state.chat_cmd(ChatCmd::Open { pane: 9, agent: "codex".into(), subscription: Some(subscription) });
            state.chat.as_ref().unwrap().generation
        };
        let deliver = |state: &mut State, generation, event: Ev| {
            state.on_net(state.link_serial, 0, Net::ChatLine { generation, line: serde_json::to_string(&event).unwrap() });
        };
        let greet = |state: &mut State, generation, id: &str| {
            deliver(state, generation, Ev::Conversation { id: id.into() });
            deliver(state, generation, Ev::Hello {
                protocol: 3, agent: "codex".into(), title: Some(id.into()), guessed: false,
            });
        };
        let history = |id: &str| Ev::History {
            items: vec![Item::Text { id: id.into(), text: id.into() }], more: false, reset: true,
        };
        let view = |state: &State| state.chat.as_ref().unwrap().model.view();
        let old = open(&mut state, 1);
        greet(&mut state, old, "old");
        deliver(&mut state, old, history("old"));
        assert_eq!(view(&state).rows.len(), 1);
        let model = &mut state.chat.as_mut().unwrap().model;
        let held = model.sending("only for old", &[]).unwrap();
        model.hold(&held);
        state.chat_cmd(ChatCmd::Close);
        let new = open(&mut state, 2);
        assert_ne!(old, new);
        assert!(std::iter::from_fn(|| wire.try_recv().ok()).any(|op| matches!(op, Out::ChatClose(g) if g == old)));
        deliver(&mut state, old, history("late"));
        assert!(view(&state).rows.is_empty());
        assert!(view(&state).title.is_empty());
        assert_eq!(view(&state).state, "connecting");
        state.chat_say("early".into(), vec![]);
        greet(&mut state, new, "new");
        deliver(&mut state, new, Ev::History { items: vec![], more: false, reset: true });
        assert_eq!(view(&state).title, "new");
        let sends = std::iter::from_fn(|| wire.try_recv().ok()).filter_map(|op| match op {
            Out::ChatLine { generation, line } => Some((generation, serde_json::from_str::<serde_json::Value>(&line).unwrap())),
            _ => None,
        }).collect::<Vec<_>>();
        assert_eq!(sends, [(new, serde_json::json!({"op":"send","text":"early","binding":"new"}))]);

        // Resume the original thread. Restore its held message alongside
        // one just typed, only after that thread's history arrives.
        let resumed = open(&mut state, 3);
        assert!(view(&state).rows.is_empty());
        state.chat_say("also for old".into(), vec![]);
        greet(&mut state, resumed, "old");
        assert!(!std::iter::from_fn(|| wire.try_recv().ok()).any(|op| matches!(op, Out::ChatLine { .. })));
        deliver(&mut state, resumed, history("old"));
        let texts = std::iter::from_fn(|| wire.try_recv().ok()).filter_map(|op| match op {
            Out::ChatLine { generation, line } if generation == resumed => {
                Some(serde_json::from_str::<serde_json::Value>(&line).unwrap()["text"].clone())
            }
            _ => None,
        }).collect::<Vec<_>>();
        assert_eq!(texts, ["only for old", "also for old"]);
    }

    #[test]
    fn codex_restarts_while_the_phone_stays_in_the_chat() {
        use thinkterm_agent_chat::{Ev, Item};
        let mut state = state();
        let _wire = chat_link(&mut state);
        state.chat_cmd(ChatCmd::Open { pane: 3, agent: "codex".into(), subscription: Some(9) });
        let chat = state.chat.as_mut().unwrap();
        let old = chat.generation;
        chat.model.apply(Ev::Hello { protocol: 3, agent: "codex".into(), title: Some("Old".into()), guessed: false });
        chat.model.apply(Ev::History {
            items: vec![Item::Text { id: "old".into(), text: "old".into() }], more: false, reset: true,
        });
        state.codex_presence(false);
        let chat = state.chat.as_ref().unwrap();
        assert!(chat.model.view().rows.is_empty());
        assert!(chat.model.has_problem());
        let revision = chat.revision;
        state.on_net(state.link_serial, 0, Net::ChatEnded { generation: old, missing: false, reason: "gone".into() });
        assert!(state.chat_redial_at.is_none());
        state.codex_presence(true);
        state.codex_presence(true);
        let chat = state.chat.as_ref().unwrap();
        assert_eq!(chat.generation, old + 1);
        assert_eq!(chat.subscription, Some(9));
        assert!(chat.revision > revision);
        assert_eq!(chat.model.view().state, "connecting");
    }

    #[test]
    fn unsent_words_kept_from_an_older_codex_bridge_survive_its_update() {
        use thinkterm_agent_chat::{Ev, Item};
        let mut state = state();
        let _wire = chat_link(&mut state);
        let open = |state: &mut State| {
            state.chat_cmd(ChatCmd::Open { pane: 4, agent: "codex".into(), subscription: Some(1) });
            state.chat.as_ref().unwrap().generation
        };
        let deliver = |state: &mut State, generation, event: Ev| {
            state.on_net(state.link_serial, 0, Net::ChatLine { generation, line: serde_json::to_string(&event).unwrap() });
        };
        let hello = || Ev::Hello { protocol: 3, agent: "codex".into(), title: None, guessed: false };
        let history = || Ev::History { items: vec![Item::Text { id: "a".into(), text: "a".into() }], more: false, reset: true };
        let rows = |state: &State| serde_json::to_string(&state.chat.as_ref().unwrap().model.view().rows).unwrap();
        // A bridge from before names no conversation.
        let old = open(&mut state);
        deliver(&mut state, old, hello());
        deliver(&mut state, old, history());
        let model = &mut state.chat.as_mut().unwrap().model;
        let held = model.sending("keep me", &[]).unwrap();
        model.hold(&held);
        state.chat_cmd(ChatCmd::Close);
        // The host is updated: its bridge names the thread first.
        let new = open(&mut state);
        assert!(rows(&state).contains("keep me"));
        deliver(&mut state, new, Ev::Conversation { id: "codex:t".into() });
        deliver(&mut state, new, hello());
        deliver(&mut state, new, history());
        assert!(rows(&state).contains("keep me"));
        assert_eq!(state.chat.as_ref().unwrap().model.binding(), Some("codex:t"));
    }

    #[test]
    fn words_left_when_codex_went_show_again_when_it_comes_back() {
        use thinkterm_agent_chat::Ev;
        let mut state = state();
        let _wire = chat_link(&mut state);
        state.chat_cmd(ChatCmd::Open { pane: 3, agent: "codex".into(), subscription: Some(9) });
        let chat = state.chat.as_mut().unwrap();
        let old = chat.generation;
        // A bridge from before: no conversation named.
        chat.model.apply(Ev::Hello { protocol: 3, agent: "codex".into(), title: None, guessed: false });
        chat.model.apply(Ev::History { items: vec![], more: false, reset: true });
        let held = chat.model.sending("while it restarts", &[]).unwrap();
        chat.model.hold(&held);
        let rows = |state: &State| serde_json::to_string(&state.chat.as_ref().unwrap().model.view().rows).unwrap();
        state.codex_presence(false);
        assert!(!rows(&state).contains("while it restarts"));
        state.on_net(state.link_serial, 0, Net::ChatEnded { generation: old, missing: false, reason: "gone".into() });
        state.codex_presence(true);
        assert!(rows(&state).contains("while it restarts"));
        assert!(state.pending_sends.is_empty());
    }

    #[test]
    fn words_held_when_the_codex_thread_closed_come_back_with_it() {
        use thinkterm_agent_chat::{Ev, Item};
        let mut state = state();
        let _wire = chat_link(&mut state);
        let open = |state: &mut State| {
            state.chat_cmd(ChatCmd::Open { pane: 6, agent: "codex".into(), subscription: Some(1) });
            state.chat.as_ref().unwrap().generation
        };
        let deliver = |state: &mut State, generation, event: Ev| {
            state.on_net(state.link_serial, 0, Net::ChatLine { generation, line: serde_json::to_string(&event).unwrap() });
        };
        let greet = |state: &mut State, generation| {
            deliver(state, generation, Ev::Conversation { id: "codex:t".into() });
            deliver(state, generation, Ev::Hello { protocol: 3, agent: "codex".into(), title: None, guessed: false });
            deliver(state, generation, Ev::History {
                items: vec![Item::Text { id: "a".into(), text: "a".into() }], more: false, reset: true,
            });
        };
        let rows = |state: &State| serde_json::to_string(&state.chat.as_ref().unwrap().model.view().rows).unwrap();
        let first = open(&mut state);
        greet(&mut state, first);
        let model = &mut state.chat.as_mut().unwrap().model;
        let held = model.sending("keep me", &[]).unwrap();
        model.hold(&held);
        // The thread closed: the bridge says its conversation went.
        deliver(&mut state, first, Ev::Conversation { id: String::new() });
        assert!(!rows(&state).contains("keep me"));
        assert_eq!(state.chat.as_ref().unwrap().model.binding(), Some(""));
        deliver(&mut state, first, Ev::Error {
            need: Some(thinkterm_agent_chat::Need::CodexThread),
            message: "the Codex conversation closed".into(), can_load: false,
        });
        state.on_net(state.link_serial, 0, Net::ChatEnded { generation: first, missing: false, reason: String::new() });
        assert!(state.chat_redial_at.is_some());
        assert!(!state.chat.as_ref().unwrap().model.has_problem());
        state.chat_cmd(ChatCmd::Close);
        let again = open(&mut state);
        greet(&mut state, again);
        assert!(rows(&state).contains("keep me"));
        assert!(state.pending_sends.is_empty());
    }

    #[test]
    fn codex_leaving_after_its_conversation_went_waits_for_it_instead_of_redialling() {
        use thinkterm_agent_chat::{Ev, Item};
        let mut state = state();
        let _wire = chat_link(&mut state);
        state.chat_cmd(ChatCmd::Open { pane: 6, agent: "codex".into(), subscription: Some(1) });
        let deliver = |state: &mut State, generation, event: Ev| {
            state.on_net(state.link_serial, 0, Net::ChatLine { generation, line: serde_json::to_string(&event).unwrap() });
        };
        let greet = |state: &mut State, generation| {
            deliver(state, generation, Ev::Conversation { id: "codex:t".into() });
            deliver(state, generation, Ev::Hello { protocol: 3, agent: "codex".into(), title: None, guessed: false });
            deliver(state, generation, Ev::History {
                items: vec![Item::Text { id: "a".into(), text: "a".into() }], more: false, reset: true,
            });
        };
        let rows = |state: &State| serde_json::to_string(&state.chat.as_ref().unwrap().model.view().rows).unwrap();
        let first = state.chat.as_ref().unwrap().generation;
        greet(&mut state, first);
        let model = &mut state.chat.as_mut().unwrap().model;
        let held = model.sending("keep me", &[]).unwrap();
        model.hold(&held);
        // Its terminal quit: the bridge says so first, and a redial is due.
        deliver(&mut state, first, Ev::Conversation { id: String::new() });
        assert!(state.chat_redial_at.is_some());
        // Then the pane is seen without Codex: no redial, the chat waits.
        state.codex_presence(false);
        assert!(state.chat_redial_at.is_none());
        let chat = state.chat.as_ref().unwrap();
        assert!(chat.waiting_for_codex);
        assert!(chat.model.has_problem());
        assert!(!rows(&state).contains("keep me"));
        // Codex starts there again: the chat opens, and what was held is back.
        state.codex_presence(true);
        let again = state.chat.as_ref().unwrap().generation;
        assert!(again != 0 && again != first);
        greet(&mut state, again);
        assert!(rows(&state).contains("keep me"));
        assert!(state.pending_sends.is_empty());
    }

    #[test]
    fn the_last_few_codex_conversations_of_a_pane_keep_their_unsent_words() {
        use thinkterm_agent_chat::Ev;
        let mut state = state();
        let _wire = chat_link(&mut state);
        for thread in ["codex:a", "codex:b", "codex:c", "codex:d", "codex:e"] {
            state.chat_cmd(ChatCmd::Open { pane: 5, agent: "codex".into(), subscription: Some(1) });
            let generation = state.chat.as_ref().unwrap().generation;
            let hello = Ev::Hello { protocol: 3, agent: "codex".into(), title: None, guessed: false };
            for event in [Ev::Conversation { id: thread.into() }, hello] {
                state.on_net(state.link_serial, 0, Net::ChatLine { generation, line: serde_json::to_string(&event).unwrap() });
            }
            let model = &mut state.chat.as_mut().unwrap().model;
            let held = model.sending(thread, &[]).unwrap();
            model.hold(&held);
            state.chat_cmd(ChatCmd::Close);
        }
        let mut kept: Vec<_> = state.pending_sends.keys().map(|(_, pane, _, binding)| (*pane, binding.clone().unwrap())).collect();
        kept.sort();
        let newest = ["codex:b", "codex:c", "codex:d", "codex:e"].map(|thread| (5, thread.to_string()));
        assert_eq!(kept, newest);
    }

    #[test]
    fn a_chat_left_keeps_its_channel_a_while_and_comes_back_on_it() {
        use crate::ssh::Out;
        use thinkterm_agent_chat::Ev;
        let mut state = state();
        let mut sent = chat_link(&mut state);
        let mut out = || {
            let mut all = Vec::new();
            while let Ok(one) = sent.try_recv() {
                all.push(match one {
                    Out::ChatOpen { pane, generation } => format!("open {pane} #{generation}"),
                    Out::ChatClose(generation) => format!("close #{generation}"),
                    Out::ChatLine { generation, .. } => format!("line #{generation}"),
                    _ => continue,
                });
            }
            all
        };
        let hello = || Ev::Hello {
            protocol: 2,
            agent: "pi".into(),
            title: None,
            guessed: false,
        };
        state.chat_cmd(ChatCmd::Open { pane: 3, agent: "pi".into(), subscription: None });
        assert_eq!(out(), ["open 3 #1"]);
        state.chat.as_mut().unwrap().model.apply(hello());
        state.chat.as_mut().unwrap().model.apply(Ev::History {
            items: Vec::new(),
            more: false,
            reset: true,
        });
        // Another chat: the one left keeps its channel, its lines taken in.
        state.chat_cmd(ChatCmd::Open { pane: 4, agent: "pi".into(), subscription: None });
        assert_eq!(out(), ["open 4 #2"]);
        assert_eq!(state.chats_kept[0].channel.map(|(generation, _)| generation), Some(1));
        // Back to it: on the same channel, nothing opened again.
        state.chat_cmd(ChatCmd::Open { pane: 3, agent: "pi".into(), subscription: None });
        let chat = state.chat.as_ref().unwrap();
        assert_eq!((chat.pane, chat.generation), (3, 1));
        assert_eq!(chat.model.view().state, "idle", "connected, as it was");
        // Pane 4's never got to its agent: its channel closed as it was left.
        assert_eq!(out(), ["close #2"]);
        assert!(state.chats_kept.iter().all(|kept| kept.channel.is_none()));
        // Left long enough: its channel closes, and opened again it opens anew.
        state.chat_cmd(ChatCmd::Close);
        assert!(out().is_empty());
        let kept = state.chats_kept.iter_mut().find(|kept| kept.pane == 3).unwrap();
        if let Some(long_ago) = kept.left.checked_sub(CHANNEL_KEPT_FOR) {
            kept.left = long_ago;
            state.expire_kept_chats();
            assert_eq!(out(), ["close #1"]);
            state.chat_cmd(ChatCmd::Open { pane: 3, agent: "pi".into(), subscription: None });
            assert_eq!(out(), ["open 3 #3"]);
        }
        // A connection gone takes the kept channels with it.
        state.chat.as_mut().unwrap().model.apply(hello());
        state.chat_cmd(ChatCmd::Close);
        assert!(state.chats_kept.iter().any(|kept| kept.channel.is_some()));
        state.forget_kept_channels();
        assert!(state.chats_kept.iter().all(|kept| kept.channel.is_none()));
    }

    #[test]
    fn hidden_queries_are_counted_at_send_even_if_visibility_changes_before_sampling() {
        use thinkterm_session::host::PduLink;
        let _recording = crate::performance::tests::recording_session();
        let history = Arc::new(network::Network::default());
        network::bind_core(history.clone());
        let mut state = state();
        let (link, _wire) = crate::link::test_link_open();
        let ask = || {
            drop(link.request(Pdu::ListPanes(codec::ListPanes {})));
            drop(link.request(Pdu::GetThinkTermSessionState(codec::GetThinkTermSessionState {})));
            drop(link.request(Pdu::GetAgentStatuses(codec::GetAgentStatuses {})));
        };
        ask();
        state.handle(Cmd::SetShown(false));
        ask();
        state.handle(Cmd::ListViews(true, None));
        ask();
        state.handle(Cmd::SetShown(true));
        let row: serde_json::Value = serde_json::from_str(&history.take(false)).unwrap();
        assert_eq!(row["hidden_layout_requests"], 1);
        assert_eq!(row["hidden_session_requests"], 1);
        let empty: serde_json::Value = serde_json::from_str(&history.take(false)).unwrap();
        assert_eq!(empty["hidden_layout_requests"], 0);
        assert_eq!(empty["hidden_session_requests"], 0);
    }

    #[test]
    fn an_unobserved_dial_waits_longer_only_until_its_views_return() {
        for show in [Cmd::SetShown(true), Cmd::ListViews(true, None), Cmd::MonitorStart(5)] {
            let mut state = state();
            state.redialing = true;
            state.handle(Cmd::SetShown(false));
            for _ in 0..8 {
                state.redial_at = None;
                assert!(state.dial_failed("timed out"));
            }
            assert!(state.redial_at.unwrap() > Instant::now() + REDIAL_MOST);
            assert_eq!(state.redial_wait, UNOBSERVED_REDIAL_MOST);
            state.handle(show);
            assert!(state.redial_at.unwrap() <= Instant::now());
            assert_eq!(state.redial_wait, REDIAL_FIRST);
            state.redial_at = None;
            assert!(!state.dial_failed("the host refused the login"));
            state.handle(Cmd::SetShown(true));
            assert!(state.redial_at.is_none());
        }
    }

    #[test]
    fn a_dial_that_failed_is_made_again_unless_it_would_fail_again() {
        let mut state = state();
        state.redialing = true;
        state.ssh = Some(SshParams {
            request_id: String::new(),
            host: "h".into(),
            port: 22,
            user: "u".into(),
            auth: crate::ssh::Auth::Password(String::new()),
            known_host: Some("SHA256:old".into()),
            remote_command: String::new(),
            keepalive_secs: 0,
            jump: None,
            other_addresses: Vec::new(),
            quic: false,
            quic_tailnet: false,
        });
        state.conn = Conn::Disconnected("connection refused".into());
        assert!(state.dial_failed("ssh transport: Connection refused (os error 111)"));
        assert!(state.redial_at.is_some(), "a host not there yet is dialled again");
        // Still on its way, so the app keeps it up and the background
        // takes it as a dial.
        assert_eq!(state.status, "connecting to u@h:22");
        // The same failure told again (the link closed too) counts once.
        assert!(state.dial_failed("disconnected: the link closed"));
        assert_eq!((state.redial_tries, state.redial_wait), (1, REDIAL_FIRST * 2));
        for _ in 0..10 {
            state.redial_at = None;
            state.dial_failed("timed out");
        }
        assert_eq!(state.redial_wait, REDIAL_MOST, "the wait stops growing");

        // Tried enough: until the phone comes back, or a tap.
        state.redial_at = None;
        state.redial_tries = REDIAL_TRIES;
        assert!(!state.dial_failed("timed out"));
        assert!(state.redial_at.is_none());
        state.handle(Cmd::CheckConnection);
        assert!(state.redial_at.is_some() && state.redial_tries == 0, "back to the app: at once");

        // A login refused fails the same way again: a tap, not a wait, and
        // not the network coming back either.
        state.redial_at = None;
        assert!(!state.dial_failed("ssh: the host refused the login for user"));
        assert!(state.redial_at.is_none() && state.redial_lasting);
        state.handle(Cmd::CheckConnection);
        assert!(state.redial_at.is_none(), "what fails again is not made again");
        // Nor does a Windows computer without its session server start one.
        for reason in [crate::ssh::NO_ANSWER, crate::ssh::NO_SERVER] {
            state.redial_lasting = false;
            assert!(
                !state.dial_failed(reason) && state.redial_lasting,
                "{reason}"
            );
        }

        // The auto-reconnect setting turned off: no wait for a dial.
        state.redial_lasting = false;
        assert!(state.dial_failed("timed out"));
        state.handle(Cmd::SetSetting {
            key: "auto-reconnect".into(),
            value: "false".into(),
        });
        assert!(!state.redialing && state.redial_at.is_none());
        assert!(!state.dial_failed("timed out"), "off: it says failed");
        // And on again: what failed is dialled at once.
        state.handle(Cmd::SetSetting {
            key: "auto-reconnect".into(),
            value: "true".into(),
        });
        assert!(state.redialing && state.redial_at.is_some() && state.redial_tries == 0);
        // A host key forgotten is forgotten for the next dial too.
        state.handle(Cmd::ForgetHostKey);
        assert_eq!(state.ssh.as_ref().unwrap().known_host, None);

        // Disconnected when asked: nothing is dialled again by itself, and
        // no login is kept.
        state.handle(Cmd::Disconnect);
        assert!(state.ssh.is_none());
        assert!(state.redial_at.is_none() && !state.redialing);
        assert!(!state.dial_failed("timed out"));
        assert!(state.redial_at.is_none());
    }

    #[test]
    fn quic_is_off_until_the_shell_turns_it_on() {
        let mut state = state();
        assert!(!state.quic_allowed(), "no setting given: off");
        let set = |value: &str| Cmd::SetSetting { key: "quic".into(), value: value.into() };
        state.handle(set("true"));
        assert!(state.quic_allowed());
        state.handle(set("false"));
        assert!(!state.quic_allowed());
    }

    fn quic_params() -> SshParams {
        SshParams {
            request_id: String::new(),
            host: "box.example".into(),
            port: 22,
            user: "someone".into(),
            auth: crate::ssh::Auth::Password(String::new()),
            known_host: Some("SHA256:old".into()),
            remote_command: String::new(),
            keepalive_secs: 0,
            jump: None,
            other_addresses: Vec::new(),
            quic: false,
            quic_tailnet: false,
        }
    }

    /// QUIC through the app's own tailnet node has a switch of its own, off
    /// unless the shell turns it on, and goes only with QUIC itself on: the
    /// next dial follows both.
    #[test]
    fn quic_through_the_tailnet_is_off_until_both_switches_are_on() {
        let mut state = state();
        state.ssh = Some(quic_params());
        assert!(!state.quic_tailnet_allowed(), "no setting given: off");
        let set = |key: &str, value: &str| Cmd::SetSetting {
            key: key.into(),
            value: value.into(),
        };
        state.handle(set("quic_tailnet", "true"));
        assert!(!state.quic_tailnet_allowed(), "not without QUIC itself");
        assert!(!state.ssh.as_ref().unwrap().quic_tailnet);
        state.handle(set("quic", "true"));
        let ssh = state.ssh.as_ref().unwrap();
        assert!(ssh.quic && ssh.quic_tailnet, "the next dial follows both");
        state.handle(set("quic", "false"));
        let ssh = state.ssh.as_ref().unwrap();
        assert!(!ssh.quic && !ssh.quic_tailnet, "QUIC off: none through the tailnet either");
        state.handle(set("quic", "true"));
        state.handle(set("quic_tailnet", "false"));
        let ssh = state.ssh.as_ref().unwrap();
        assert!(ssh.quic && !ssh.quic_tailnet);
    }

    /// A host key forgotten takes what the host's server said for QUIC with
    /// it: the next connection signs in first, and asks again.
    #[test]
    fn a_forgotten_host_key_takes_what_quic_kept_for_the_host() {
        let _one = crate::quic::one_at_a_time();
        let mut state = state();
        let params = SshParams { quic: true, ..quic_params() };
        state.ssh = Some(params.clone());
        let target = crate::quic::target(&params).unwrap();
        crate::quic::keep_a_ticket(&target, &[7; thinkterm_quic::PUBLIC_KEY_LEN], &["192.0.2.7:60001".parse().unwrap()]);
        assert!(crate::quic::has_ticket(&target));
        state.handle(Cmd::ForgetHostKey);
        assert!(!crate::quic::has_ticket(&target));
        assert_eq!(state.ssh.as_ref().unwrap().known_host, None);
    }

    #[test]
    fn changing_a_closed_hosts_pin_retires_its_ticket_even_if_changed_back() {
        let _one = crate::quic::one_at_a_time();
        let params = SshParams { quic: true, ..quic_params() };
        let target = crate::quic::target(&params).unwrap();
        crate::quic::keep_a_ticket(&target, &[7; thinkterm_quic::PUBLIC_KEY_LEN], &["192.0.2.7:60001".parse().unwrap()]);
        assert!(crate::quic::has_ticket(&target));
        crate::retire_host_key(params.host.clone(), params.port, params.user.clone());
        assert!(!crate::quic::has_ticket(&target));
        assert!(crate::quic::redial(&crate::quic::target(&params).unwrap()).is_none());
    }

    #[test]
    fn forgetting_a_disconnected_host_revokes_its_quic_ticket() {
        let _one = crate::quic::one_at_a_time();
        let mut state = state();
        let params = SshParams { quic: true, ..quic_params() };
        let target = crate::quic::target(&params).unwrap();
        state.last_host = Some((params.host.clone(), params.port, params.user.clone()));
        state.ssh = Some(params.clone());
        crate::quic::keep_a_ticket(&target, &[7; thinkterm_quic::PUBLIC_KEY_LEN], &["192.0.2.7:60001".parse().unwrap()]);
        state.handle(Cmd::Disconnect);
        assert!(state.ssh.is_none());
        assert!(crate::quic::has_ticket(&target));
        state.handle(Cmd::ForgetHostKey);
        assert!(!crate::quic::has_ticket(&target));
        let approved_again = crate::quic::target(&params).unwrap();
        assert!(crate::quic::redial(&approved_again).is_none());
    }

    #[test]
    fn a_shell_that_reads_no_views_is_made_none_but_still_told() {
        let changes = Arc::default();
        let mut state = state_with(&changes, false);
        state.views_made = Instant::now() - VIEWS_EVERY;
        state.publish_views();
        assert_eq!(state.published.lock().unwrap().views.revision, 0);
        assert_eq!(changes.load(Ordering::Relaxed), 1, "it pulls each view itself");
        state.handle(Cmd::ViewsRead);
        assert!(state.views_dirty.get(), "the first read has them made");
    }

    #[test]
    fn attach_uses_the_replayed_font_without_changing_the_connection_default() {
        let mut state = state();
        state.size_pt = 18.0;
        for (value, expected) in [
            (r#"{"mode":"pinned","pt":11}"#, 11.0),
            (r#"{"mode":"pinned","pt":90}"#, 72.0),
            (r#"{"mode":"follow"}"#, 18.0),
        ] {
            state.handle(Cmd::SetSetting { key: "font".into(), value: value.into() });
            assert_eq!(state.attach_font_pt(), expected);
        }
    }

    #[test]
    fn only_new_or_fresh_rows_wake_the_reader_without_reloading_views() {
        let changes = Arc::default();
        let mut state = state_with(&changes, true);
        let (tx, rx) = std::sync::mpsc::channel();
        state.notify = Arc::new(QuietNotify { changes: Arc::clone(&changes), publications: Some(tx) });
        state.views_dirty.set(false);
        state.screen_dirty = true;
        state.views_made = Instant::now() - VIEWS_EVERY;
        state.publish_views();
        assert!(!state.screen_dirty, "a paint makes no rows nobody wants");
        assert!(rx.try_recv().is_err());
        state.handle(Cmd::WantScreen(true));
        assert!(state.screen_wanted && state.screen_dirty, "wanted rows are made at once");
        state.publish_views();
        assert!(!state.screen_dirty);
        assert_eq!(rx.try_recv().unwrap().0, "screen_changed");
        state.screen_dirty = true;
        state.views_made = Instant::now() - VIEWS_EVERY;
        state.publish_views();
        assert!(rx.try_recv().is_err(), "unchanged rows leave the reader asleep");
        state.published.lock().unwrap().screen = "old rows".into();
        state.screen_dirty = true;
        state.views_made = Instant::now() - VIEWS_EVERY;
        state.publish_views();
        assert_eq!(rx.try_recv().unwrap().0, "screen_changed");
        assert_eq!(changes.load(Ordering::Relaxed), 0, "rows alone come without on_change");
    }

    #[test]
    fn a_status_change_marks_the_views_stale() {
        let mut state = state();
        state.views_dirty.set(false);
        state.set_status("connecting to example");
        assert!(state.views_dirty.get());
    }

    #[test]
    fn uncovering_requests_the_terminal_even_after_a_covered_frame_was_serviced() {
        let mut state = state();
        state.handle(Cmd::SetTerminalCovered(true));
        state.request_frame();
        state.handle(Cmd::Render);
        assert!(state.terminal_covered);
        assert_eq!(state.stats.frames, 0);
        assert!(!state.platform.frame_pending());

        state.handle(Cmd::SetTerminalCovered(false));
        assert!(!state.terminal_covered);
        assert!(state.platform.frame_pending());
    }

    #[test]
    fn shown_reaches_the_platform_once_per_change() {
        let mut state = state();
        assert!(state.platform.shown(), "shown until the shell says otherwise");
        state.handle(Cmd::SetShown(false));
        assert!(!state.platform.shown());
        assert!(!state.platform.set_shown(false), "a repeat is no change");
        state.handle(Cmd::SetShown(true));
        assert!(state.platform.shown());
    }

    fn attached() -> Attached {
        Attached {
            pane_id: 1,
            tab_id: 2,
            window_id: 3,
            workspace: String::new(),
            title: String::new(),
            dims: Default::default(),
            alt_screen: false,
            server_version: String::new(),
            server_id: String::new(),
        }
    }

    #[cfg(any(target_os = "macos", target_os = "android"))]
    #[test]
    #[ignore = "requires a native GPU adapter"]
    fn listed_session_attaches_without_a_drawable() {
        use thinkterm_web::raster::{GlyphPlatform, ScratchGeometry, TextPainter};
        struct ListPainter;
        impl GlyphPlatform for ListPainter {
            fn now_ms(&self) -> f64 { 0.0 }
            fn painter(&self, _: &ScratchGeometry, _: &str) -> Result<Box<dyn TextPainter>> {
                panic!("a listed session must not paint")
            }
        }
        let mut state = state();
        state.handle(Cmd::SetShown(false));
        let (link, _out) = crate::link::test_link_open();
        state.link = Some(link);
        let face = Face::new("mono", include_bytes!("../../assets/fonts/JetBrainsMono-Regular.ttf").to_vec(), 0).unwrap();
        state.fonts = Some(Rc::new(FontSet::new(vec![face]).unwrap()));
        state.glyph_platform = Some(Rc::new(ListPainter));
        let font = |pt| Cmd::SetSetting {
            key: "font".into(), value: format!(r#"{{"mode":"pinned","pt":{pt}}}"#),
        };
        state.handle(font(6));
        state.conn = Conn::Attaching;
        state.handle(Cmd::ListViews(true, Some((1170, 2532, 3.0))));
        assert!(state.attaching && state.gpu.is_none(), "the handshake starts without a device");
        let mut reply = attached();
        reply.dims.cols = 80;
        reply.dims.viewport_rows = 24;
        state.on_attached(state.link_serial, Ok(reply));
        assert_eq!(state.conn, Conn::Ready);
        let app = state.app.as_ref().unwrap();
        assert_eq!(app.focused_pane(), 1);
        assert_eq!(app.with_gpu(|gpu| (gpu.has_surface(), gpu.size())), (false, (1170, 2532)));
        app.frame();
        assert!(!app.fit_mobile_atlases(false, MOBILE_ATLAS_SIDE), "already compact on attach");
        // iOS replays the pending size before showing a listed host or uncovering chat.
        assert_eq!(serde_json::from_str::<serde_json::Value>(&app.layout_view()).unwrap()["font_pt"], 6.0);
        state.handle(font(40));
        let app = state.app.as_ref().unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&app.layout_view()).unwrap()["font_pt"], 40.0);
        assert!(app.fit_mobile_atlases(true, MOBILE_ATLAS_SIDE), "restore before displaying");
        state.handle(Cmd::SetTerminalCovered(true));
        state.handle(font(6));
        state.handle(Cmd::MemoryWarning);
        assert!(!state.app.as_ref().unwrap().fit_mobile_atlases(false, MOBILE_ATLAS_SIDE));
        state.handle(font(40));
        state.handle(Cmd::SetTerminalCovered(false));
        let restored = state.app.as_ref().unwrap().layout_view();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&restored).unwrap()["font_pt"], 40.0);
        state.handle(Cmd::ListViews(false, None));
        assert_eq!(state.conn, Conn::Ready);
        state.disconnect();
        assert!(state.gpu.is_none() && state.fonts.is_none());
    }

    #[test]
    fn a_memory_warning_evicts_only_closed_chats() {
        let mut state = state();
        let open = |state: &mut State, pane| state.chat_cmd(ChatCmd::Open {
            pane, agent: "pi".into(), subscription: None,
        });
        open(&mut state, 1);
        state.chat_cmd(ChatCmd::Close);
        open(&mut state, 2);
        assert_eq!(state.chats_kept.len(), 1);
        state.handle(Cmd::MemoryWarning);
        assert!(state.chats_kept.is_empty());
        assert_eq!(state.chat.as_ref().unwrap().pane, 2);
    }

    #[test]
    fn queued_sends_survive_chat_eviction_and_wait_for_the_matching_history() {
        use crate::ssh::Out;
        use thinkterm_agent_chat::{Attachment, Ev, Item};

        for eviction in ["memory warning", "capacity", "expiry"] {
            let mut state = state();
            let mut wire = chat_link(&mut state);
            let open = |state: &mut State, pane, agent: &str| state.chat_cmd(ChatCmd::Open {
                pane, agent: agent.into(), subscription: None,
            });
            open(&mut state, 3, "pi");
            let model = &mut state.chat.as_mut().unwrap().model;
            model.apply(Ev::History {
                items: vec![Item::Text { id: "old".into(), text: "evict this transcript".into() }],
                more: false, reset: true,
            });
            model.lost();
            let file = Attachment { name: "example.txt".into(), path: Some("/tmp/example.txt".into()), ..Default::default() };
            state.chat_say("first".into(), vec![file.clone()]);
            state.chat_say("second".into(), vec![]);
            state.chat_cmd(ChatCmd::Close);
            match eviction {
                "capacity" => for i in 0..CHATS_KEPT {
                    open(&mut state, 10 + i as u32, "pi");
                    state.chat_cmd(ChatCmd::Close);
                },
                "expiry" => {
                    state.chats_kept[0].left -= CHAT_KEPT_FOR;
                    state.expire_kept_chats();
                }
                _ => state.handle(Cmd::MemoryWarning),
            }
            assert_eq!(state.pending_sends.len(), 1, "{eviction}");
            state.handle(Cmd::MemoryWarning);
            assert!(state.chats_kept.is_empty());
            // The same pane number on another server or with another agent cannot take the sends.
            state.link.as_ref().unwrap().lease_mut().server_id = Some("server-b".into());
            open(&mut state, 3, "pi");
            state.link.as_ref().unwrap().lease_mut().server_id = Some("server-a".into());
            open(&mut state, 3, "codex");
            assert_eq!(state.pending_sends.len(), 1);
            open(&mut state, 3, "pi");
            assert!(state.pending_sends.is_empty());
            let chat = state.chat.as_ref().unwrap();
            assert_eq!(chat.model.view().rows.len(), 2, "only the outgoing rows survive");
            let generation = chat.generation;
            let event = |state: &mut State, event: Ev| state.on_net(state.link_serial, 0,
                Net::ChatLine { generation, line: serde_json::to_string(&event).unwrap() });
            let take_sends = |wire: &mut tokio::sync::mpsc::UnboundedReceiver<Out>| {
                let mut sends = Vec::new();
                while let Ok(msg) = wire.try_recv() {
                    if let Out::ChatLine { line, .. } = msg {
                        if let ChatOp::Send { text, attachments, .. } = serde_json::from_str(&line).unwrap() {
                            sends.push((text, attachments));
                        }
                    }
                }
                sends
            };
            event(&mut state, Ev::Hello { protocol: 3, agent: "pi".into(), title: None, guessed: false });
            assert!(take_sends(&mut wire).is_empty());
            event(&mut state, Ev::History { items: vec![], more: false, reset: true });
            assert_eq!(take_sends(&mut wire), [("first".into(), vec![file]), ("second".into(), vec![])]);
            event(&mut state, Ev::History { items: vec![], more: false, reset: true });
            assert!(take_sends(&mut wire).is_empty());
        }
    }

    fn old_completions(serial: u64) -> Vec<Cmd> {
        vec![
            Cmd::Dialed { serial, outcome: Ok(()) },
            Cmd::Dialed { serial, outcome: Err("old dial".into()) },
            Cmd::Attached { serial, outcome: Ok(attached()) },
            Cmd::Attached { serial, outcome: Err("old handshake".into()) },
        ]
    }

    #[test]
    fn disconnect_ignores_queued_completions_without_a_successor() {
        let mut state = state();
        let old = state.link_serial;
        state.handle(Cmd::Disconnect);
        for cmd in old_completions(old) {
            state.handle(cmd);
            assert_eq!(state.conn, Conn::Idle);
            assert_eq!(state.status, "disconnected");
            assert_eq!(state.stats.errors, 0);
            assert!(!state.attaching);
            assert!(state.link.is_none());
        }
    }

    #[test]
    fn old_completions_cannot_change_a_successor_or_clear_its_handshake() {
        let mut state = state();
        let old = state.link_serial;
        state.handle(Cmd::Disconnect);
        // Install a successor without opening a real SSH connection or GPU.
        let link = crate::link::test_link();
        link.opened(None);
        state.link = Some(link.clone());
        state.conn = Conn::Connecting;
        state.set_status("new connection");
        state.attaching = true;
        for cmd in old_completions(old) {
            state.handle(cmd);
            assert_eq!(state.conn, Conn::Connecting);
            assert_eq!(state.status, "new connection");
            assert_eq!(state.stats.errors, 0);
            assert!(state.attaching);
            assert!(state.link.is_some());
            assert!(link.is_open());
        }
        // The current generation must still deliver failures normally.
        state.handle(Cmd::Attached {
            serial: state.link_serial,
            outcome: Err("current handshake".into()),
        });
        assert_eq!(state.conn, Conn::Disconnected("current handshake".into()));
        assert!(!state.attaching);
        assert!(state.link.is_none());
        assert!(!link.is_open());
    }

    /// The next request the link sent: its serial and what it asked.
    fn asked_on(wire: &mut tokio::sync::mpsc::UnboundedReceiver<crate::ssh::Out>) -> (u64, Pdu) {
        let Ok(crate::ssh::Out::Bytes(bytes, _)) = wire.try_recv() else {
            panic!("expected a request on the wire")
        };
        let decoded = Pdu::decode(bytes.as_slice()).unwrap();
        (decoded.serial, decoded.pdu)
    }

    fn answer_dimensions(link: &SshLink, serial: u64, pane_id: usize) {
        let mut bytes = vec![];
        Pdu::GetPaneRenderableDimensionsResponse(codec::GetPaneRenderableDimensionsResponse {
            pane_id,
            cursor_position: Default::default(),
            dimensions: Default::default(),
        })
        .encode(&mut bytes, serial)
        .unwrap();
        link.feed(&bytes).unwrap();
    }

    #[test]
    fn an_idle_session_needs_a_recent_mux_answer_on_this_dial() {
        let (link, mut wire) = crate::link::test_link_open();
        let mut check = ConnectionCheck::default();
        let ready = |check: &mut ConnectionCheck, now| check.terminal(now, &link, 7, 15_000.0).unwrap();
        assert!(!ready(&mut check, Instant::now()));
        let (first, asked) = asked_on(&mut wire);
        assert!(matches!(asked, Pdu::GetPaneRenderableDimensions(r) if r.pane_id == 7));
        answer_dimensions(&link, first, 7);
        let at = link.terminal_answer().unwrap().0;
        assert!(ready(&mut check, at));
        assert_eq!(check.next, Some(at + CHECK_PANE_AFTER));
        assert!(wire.try_recv().is_err());
        assert!(ready(&mut check, at + CHECK_PANE_AFTER));
        let (second, _) = asked_on(&mut wire);
        assert!(ready(&mut check, at + Duration::from_millis(4999)));
        assert!(!ready(&mut check, at + Duration::from_secs(5)));
        assert!(wire.try_recv().is_err(), "only one check at a time");
        assert!(link.is_open(), "a slow reply can still arrive");
        answer_dimensions(&link, second, 7);
        assert!(ready(&mut check, Instant::now()));

        link.recheck_terminal();
        assert!(!ready(&mut check, Instant::now()));
        let (before, _) = asked_on(&mut wire);
        let (_, mut later) = crate::link::test_dial(&link);
        link.opened(None);
        assert!(!ready(&mut check, Instant::now()));
        let (after, _) = asked_on(&mut later);
        answer_dimensions(&link, before, 7);
        assert!(!ready(&mut check, Instant::now()), "last dial's reply");
        answer_dimensions(&link, after, 7);
        assert!(ready(&mut check, Instant::now()));
    }

    #[test]
    fn a_different_pane_or_a_sidebar_refresh_cannot_confirm_the_terminal() {
        use thinkterm_session::host::PduLink;
        let (link, mut wire) = crate::link::test_link_open();
        let mut check = ConnectionCheck::default();
        link.check_pane(7);
        let (serial, _) = asked_on(&mut wire);
        answer_dimensions(&link, serial, 8);
        assert!(matches!(link.terminal_answer(), Some((_, false))));
        let _tree = link.request(Pdu::GetThinkTermTree(codec::GetThinkTermTree {}));
        let (serial, asked) = asked_on(&mut wire);
        let mut bytes = vec![];
        threads_answer(&asked).unwrap().encode(&mut bytes, serial).unwrap();
        link.feed(&bytes).unwrap();
        assert!(!check.terminal(Instant::now(), &link, 7, 15_000.0).unwrap());
        assert!(link.terminal_wait().is_none());
    }

    #[test]
    fn pings_and_other_replies_do_not_clear_a_stuck_thread_listing() {
        use thinkterm_session::host::PduLink;
        let (link, mut wire) = crate::link::test_link_open();
        let mut check = ConnectionCheck::default();
        let _listing = link.request(Pdu::ListPanes(codec::ListPanes {}));
        let (_, asked) = asked_on(&mut wire);
        assert!(matches!(asked, Pdu::ListPanes(_)));
        let at = link.terminal_wait().unwrap();
        assert!(!check.terminal(at, &link, 7, 15_000.0).unwrap());
        assert!(wire.try_recv().is_err(), "the listing already checks the mux");

        link.check_pane(7);
        let (other, _) = asked_on(&mut wire);
        answer_dimensions(&link, other, 7);
        let mut ping = Vec::new();
        Pdu::Ping(codec::Ping {}).encode(&mut ping, 0).unwrap();
        link.feed(&ping).unwrap();
        assert!(matches!(asked_on(&mut wire), (0, Pdu::Pong(_))));
        assert_eq!(link.terminal_wait(), Some(at));
        assert!(!check.terminal(at + READY_FOR, &link, 7, 15_000.0).unwrap());
        assert!(check.terminal(at + Duration::from_secs(15), &link, 7, 15_000.0).is_err());
    }

    #[test]
    fn a_stalled_keystroke_is_never_replayed_by_the_check() {
        use thinkterm_session::host::PduLink;
        let (link, mut wire) = crate::link::test_link_open();
        let mut check = ConnectionCheck::default();
        let _input = link.request(Pdu::WriteToPane(codec::WriteToPane { pane_id: 7, data: vec![b'x'] }));
        let (serial, _) = asked_on(&mut wire);
        let sent = link.terminal_wait().unwrap();
        assert!(!check.terminal(sent, &link, 7, 15_000.0).unwrap());
        // A later answer comes in while input is still waiting.
        link.check_pane(7);
        let (other, _) = asked_on(&mut wire);
        answer_dimensions(&link, other, 7);
        assert!(!check.terminal(sent + READY_FOR, &link, 7, 15_000.0).unwrap());
        assert!(wire.try_recv().is_err());
        let mut bytes = vec![];
        Pdu::UnitResponse(codec::UnitResponse {}).encode(&mut bytes, serial).unwrap();
        link.feed(&bytes).unwrap();
        assert!(check.terminal(Instant::now(), &link, 7, 15_000.0).unwrap());
        assert!(wire.try_recv().is_err());
    }

    #[test]
    fn terminal_writes_have_separate_queue_and_reply_deadlines() {
        use crate::ssh::Out;
        use thinkterm_session::host::PduLink;
        for quic in [false, true] {
            let (link, mut wire) = crate::link::test_link_open();
            link.opened(quic.then_some(crate::quic::Path::System));
            let mut check = ConnectionCheck::default();
            link.check_pane(7);
            let (first, _) = asked_on(&mut wire);
            answer_dimensions(&link, first, 7);
            let _paste = link.request(Pdu::SendPaste(codec::SendPaste { pane_id: 7, data: "example".repeat(4096) }));
            let start = link.terminal_wait().unwrap();
            let at = |seconds| start + Duration::from_secs(seconds);
            assert!(check.terminal(start, &link, 7, 15_000.0).unwrap());
            let Ok(Out::Bytes(bytes, paste)) = wire.try_recv() else { panic!("no paste") };
            let serial = Pdu::decode(bytes.as_slice()).unwrap().serial;
            link.check_pane(8);
            let Ok(Out::Bytes(_, next)) = wire.try_recv() else { panic!("no request") };
            paste.advanced(at(4), false);
            assert!(!check.terminal(at(5), &link, 7, 15_000.0).unwrap());
            paste.advanced(at(17), false);
            assert!(!check.terminal(at(19), &link, 7, 15_000.0).unwrap());
            assert_eq!(check.next, Some(at(32)));
            paste.advanced(at(21), true);
            next.advanced(at(25), true);
            assert!(!check.terminal(at(35), &link, 7, 15_000.0).unwrap());
            assert_eq!(check.next, Some(at(36)), "later writes cannot hide a missing reply");
            let mut reply = vec![];
            Pdu::UnitResponse(codec::UnitResponse {}).encode(&mut reply, serial).unwrap();
            link.feed(&reply).unwrap();
            assert!(!check.terminal(at(36), &link, 7, 15_000.0).unwrap());
            assert!(check.terminal(at(40), &link, 7, 15_000.0).is_err());
            assert!(wire.is_empty(), "never resend the paste");
        }
    }

    #[test]
    fn only_a_shared_ssh_upload_can_delay_the_terminal() {
        for quic in [false, true] {
            let (link, _wire) = crate::link::test_link_open();
            link.opened(quic.then_some(crate::quic::Path::System));
            let mut check = ConnectionCheck::default();
            link.upload(1, "example".into(), "example".into(), false).unwrap();
            link.check_pane(7);
            let start = link.terminal_wait().unwrap();
            let at = |seconds| start + Duration::from_secs(seconds);
            assert!(!check.terminal(start, &link, 7, 15_000.0).unwrap());
            if quic {
                link.window_moved(true, at(14));
                assert!(check.terminal(at(15), &link, 7, 15_000.0).is_err());
            } else {
                assert!(!check.terminal(at(15), &link, 7, 15_000.0).unwrap());
                link.window_moved(true, at(21));
                assert!(!check.terminal(at(38), &link, 7, 15_000.0).unwrap());
                assert!(check.terminal(at(51), &link, 7, 15_000.0).is_err());
            }
        }
    }

    #[test]
    fn a_request_behind_a_slow_response_keeps_its_progress_when_the_buffer_drains() {
        let (link, mut wire) = crate::link::test_link_open();
        let mut check = ConnectionCheck::default();
        link.check_pane(7);
        let (first, _) = asked_on(&mut wire);
        link.check_pane(8);
        let (second, _) = asked_on(&mut wire);
        let start = link.terminal_wait().unwrap();
        check.terminal(start, &link, 7, 15_000.0).unwrap();
        let mut bytes = vec![];
        Pdu::GetPaneRenderableDimensionsResponse(codec::GetPaneRenderableDimensionsResponse {
            pane_id: 7, cursor_position: Default::default(), dimensions: Default::default(),
        }).encode(&mut bytes, first).unwrap();
        link.feed(&bytes[..bytes.len() - 1]).unwrap();
        let progress = link.partial_at().unwrap();
        link.feed(&bytes[bytes.len() - 1..]).unwrap();
        let due = link.terminal_wait().unwrap() + Duration::from_secs(15);
        assert!(!check.terminal(due, &link, 7, 15_000.0).unwrap());
        assert!(check.next.unwrap() >= progress + Duration::from_secs(15));
        answer_dimensions(&link, second, 8);
        assert!(check.terminal(Instant::now(), &link, 8, 15_000.0).unwrap());
    }

    #[test]
    fn a_partial_answer_extends_the_drop_deadline_but_cannot_turn_the_dot_green() {
        let (link, mut wire) = crate::link::test_link_open();
        let mut check = ConnectionCheck::default();
        let mut bytes = Vec::new();
        link.check_pane(7);
        let (serial, _) = asked_on(&mut wire);
        Pdu::GetPaneRenderableDimensionsResponse(codec::GetPaneRenderableDimensionsResponse {
            pane_id: 7,
            cursor_position: Default::default(),
            dimensions: Default::default(),
        }).encode(&mut bytes, serial).unwrap();
        let start = link.terminal_wait().unwrap();
        check.terminal(start, &link, 7, 15_000.0).unwrap();
        link.feed(&bytes[..bytes.len() - 1]).unwrap();
        let partial = link.partial_at().unwrap();
        assert!(!check.terminal(start + Duration::from_secs(15), &link, 7, 15_000.0).unwrap());
        assert_eq!(check.next, Some(partial + Duration::from_secs(15)));
        link.feed(&bytes[bytes.len() - 1..]).unwrap();
        assert!(check.terminal(Instant::now(), &link, 7, 15_000.0).unwrap());
    }

    /// The server's version, asked for on `link` and given `limit_ms` to
    /// come; what came of it is left in the cell.
    fn ask_version(
        state: &State,
        link: &SshLink,
        limit_ms: f64,
    ) -> Rc<RefCell<Option<Result<usize, anyhow::Error>>>> {
        let got = Rc::new(RefCell::new(None));
        let (link, platform, cell) = (link.clone(), Rc::clone(&state.platform), Rc::clone(&got));
        state
            .pool
            .spawner()
            .spawn_local(async move {
                let asked = thinkterm_session::host::request(
                    &link,
                    Pdu::GetCodecVersion(codec::GetCodecVersion {}),
                    |pdu| match pdu {
                        Pdu::GetCodecVersionResponse(v) => Ok(v.codec_vers),
                        other => Err(other),
                    },
                );
                *cell.borrow_mut() =
                    Some(answered_within(&*platform, limit_ms, "the handshake", || link.heard(), asked).await);
            })
            .unwrap();
        got
    }

    /// The server's version, as the answer to the request `serial`.
    fn answer_version(link: &SshLink, serial: u64) {
        link.feed(&version_answer(serial)).unwrap();
    }

    /// The bytes of the server's version, as the answer to `serial`.
    fn version_answer(serial: u64) -> Vec<u8> {
        let mut bytes = vec![];
        Pdu::GetCodecVersionResponse(codec::GetCodecVersionResponse {
            codec_vers: codec::CODEC_VERSION,
            version_string: "test".into(),
            server_id: "server-a".into(),
            executable_path: "thinkterm-mux-server".into(),
            config_file_path: None,
        })
        .encode(&mut bytes, serial)
        .unwrap();
        bytes
    }

    /// Fire what is due once `wait` has passed.
    fn fire_after(state: &mut State, wait: Duration) {
        std::thread::sleep(wait);
        state.platform.fire_due();
        state.pool.run_until_stalled();
    }

    #[test]
    fn an_answer_in_time_is_taken_and_its_limit_let_go() {
        let mut state = state();
        let (link, mut wire) = crate::link::test_link_open();
        let got = ask_version(&state, &link, 60_000.0);
        state.pool.run_until_stalled();
        assert!(
            state.platform.next_deadline().is_some(),
            "the limit runs while the answer is awaited"
        );
        let (serial, asked) = asked_on(&mut wire);
        assert!(matches!(asked, Pdu::GetCodecVersion(_)));
        answer_version(&link, serial);
        state.pool.run_until_stalled();
        assert_eq!(got.borrow_mut().take().unwrap().unwrap(), codec::CODEC_VERSION);
        assert!(state.platform.next_deadline().is_none(), "the limit goes with the answer");
    }

    #[test]
    fn a_limit_whose_timer_is_let_go_unfired_waits_for_the_answer() {
        let mut state = state();
        let (link, mut wire) = crate::link::test_link_open();
        let got = ask_version(&state, &link, 100.0);
        state.pool.run_until_stalled();
        // As when the App the timers belonged to is gone.
        state.platform.clear_timers();
        std::thread::sleep(Duration::from_millis(150));
        state.platform.fire_due();
        state.pool.run_until_stalled();
        assert!(got.borrow().is_none(), "no limit without its timer");
        let (serial, _) = asked_on(&mut wire);
        answer_version(&link, serial);
        state.pool.run_until_stalled();
        assert_eq!(got.borrow_mut().take().unwrap().unwrap(), codec::CODEC_VERSION);
    }

    #[test]
    fn an_answer_that_does_not_come_fails_at_its_limit() {
        let mut state = state();
        let (link, _wire) = crate::link::test_link_open();
        let asked_at = Instant::now();
        let got = ask_version(&state, &link, 100.0);
        while got.borrow().is_none() {
            assert!(asked_at.elapsed() < Duration::from_secs(10), "never given up");
            std::thread::sleep(Duration::from_millis(5));
            state.platform.fire_due();
            state.pool.run_until_stalled();
        }
        assert!(asked_at.elapsed() >= Duration::from_millis(100));
        let err = got.borrow_mut().take().unwrap().unwrap_err();
        assert!(err.is::<thinkterm_web::attach::Unanswered>(), "{err:#}");
        assert_eq!(format!("{err:#}"), "the server did not answer the handshake within 0.1 s");
    }

    #[test]
    fn an_answer_coming_in_slowly_is_waited_for() {
        let mut state = state();
        let (link, mut wire) = crate::link::test_link_open();
        let started = Instant::now();
        let got = ask_version(&state, &link, 100.0);
        state.pool.run_until_stalled();
        let (serial, _) = asked_on(&mut wire);
        let answer = version_answer(serial);
        let parts: Vec<&[u8]> = answer.chunks(answer.len().div_ceil(3)).collect();
        assert_eq!(parts.len(), 3);
        // A part comes in each time before the limit runs out.
        for part in &parts[..2] {
            std::thread::sleep(Duration::from_millis(50));
            link.feed(part).unwrap();
            fire_after(&mut state, Duration::from_millis(70));
            assert!(got.borrow().is_none(), "waited for while it comes");
        }
        link.feed(parts[2]).unwrap();
        state.pool.run_until_stalled();
        assert_eq!(got.borrow_mut().take().unwrap().unwrap(), codec::CODEC_VERSION);
        assert!(started.elapsed() >= Duration::from_millis(200), "past its limit twice");
        state.pool.run_until_stalled();
        assert!(state.platform.next_deadline().is_none(), "the limit goes with the answer");
    }

    #[test]
    fn a_limit_counts_from_the_last_thing_heard() {
        let mut state = state();
        let (link, mut wire) = crate::link::test_link_open();
        let asked_at = Instant::now();
        let got = ask_version(&state, &link, 300.0);
        state.pool.run_until_stalled();
        let _ = asked_on(&mut wire);
        std::thread::sleep(Duration::from_millis(50));
        // Something else the server says meanwhile.
        let mut push = vec![];
        Pdu::PaneRemoved(codec::PaneRemoved { pane_id: 1 }).encode(&mut push, 0).unwrap();
        link.feed(&push).unwrap();
        while got.borrow().is_none() {
            assert!(asked_at.elapsed() < Duration::from_secs(10), "never given up");
            fire_after(&mut state, Duration::from_millis(5));
        }
        let waited = asked_at.elapsed();
        assert!(got.borrow_mut().take().unwrap().unwrap_err().is::<thinkterm_web::attach::Unanswered>());
        // The limit after what came, not after the ask, nor a whole limit
        // after the look that saw it come.
        assert!(waited >= Duration::from_millis(350), "{waited:?}");
        assert!(waited < Duration::from_millis(550), "{waited:?}");
    }

    #[test]
    fn a_ping_does_not_keep_an_answer_waited_for() {
        let mut state = state();
        let (link, mut wire) = crate::link::test_link_open();
        let asked_at = Instant::now();
        let got = ask_version(&state, &link, 100.0);
        state.pool.run_until_stalled();
        let _ = asked_on(&mut wire);
        // The server's ping, which the link answers by itself.
        let mut ping = vec![];
        Pdu::Ping(codec::Ping {}).encode(&mut ping, 0).unwrap();
        link.feed(&ping).unwrap();
        assert!(matches!(asked_on(&mut wire).1, Pdu::Pong(_)));
        assert_eq!(link.heard(), 0, "a ping is not heard");
        while got.borrow().is_none() {
            assert!(asked_at.elapsed() < Duration::from_secs(10), "never given up");
            fire_after(&mut state, Duration::from_millis(5));
        }
        let err = got.borrow_mut().take().unwrap().unwrap_err();
        assert!(err.is::<thinkterm_web::attach::Unanswered>(), "{err:#}");
    }

    /// Pings, and answers to the link's own (`ssh::Out::Probe`), coming
    /// in pieces with looks between them keep no answer waited for: the
    /// limit runs from the ask as though nothing came.
    #[test]
    fn pings_coming_in_pieces_do_not_keep_an_answer_waited_for() {
        let mut state = state();
        let (link, mut wire) = crate::link::test_link_open();
        let asked_at = Instant::now();
        let got = ask_version(&state, &link, 300.0);
        state.pool.run_until_stalled();
        let _ = asked_on(&mut wire);
        let encode = |pdu: Pdu| {
            let mut bytes = vec![];
            pdu.encode(&mut bytes, 0).unwrap();
            bytes
        };
        let (ping, pong) = (encode(Pdu::Ping(codec::Ping {})), encode(Pdu::Pong(codec::Pong {})));
        let mut pieces = [&ping[..1], &ping[1..], &pong[..1], &pong[1..]].into_iter().cycle();
        while got.borrow().is_none() {
            assert!(asked_at.elapsed() < Duration::from_secs(10), "never given up");
            link.feed(pieces.next().unwrap()).unwrap();
            // Longer than a look (the limit's fifteenth).
            fire_after(&mut state, Duration::from_millis(25));
        }
        let waited = asked_at.elapsed();
        assert!(got.borrow_mut().take().unwrap().unwrap_err().is::<thinkterm_web::attach::Unanswered>());
        assert!(waited < Duration::from_millis(500), "{waited:?}");
    }

    #[test]
    fn a_limit_held_up_while_the_app_was_frozen_starts_again() {
        let mut state = state();
        let (link, mut wire) = crate::link::test_link_open();
        let got = ask_version(&state, &link, 100.0);
        state.pool.run_until_stalled();
        let (serial, _) = asked_on(&mut wire);
        // Nothing ran for longer than the limit and then some: the answer
        // may be waiting to be read.
        let held_up = Duration::from_secs_f64(thinkterm_web::attach::ANSWER_HELD_UP_MS / 1000.0);
        fire_after(&mut state, Duration::from_millis(100) + held_up + Duration::from_millis(100));
        assert!(got.borrow().is_none(), "a limit come late starts again");
        answer_version(&link, serial);
        state.pool.run_until_stalled();
        assert_eq!(got.borrow_mut().take().unwrap().unwrap(), codec::CODEC_VERSION);
    }

    #[test]
    fn a_handshake_left_unanswered_lets_the_link_go_and_dials_again() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut state = State::new(
            tx,
            Box::new(QuietNotify { changes: Arc::default(), publications: None }),
            Arc::new(Mutex::new(Published::default())),
            Arc::new(AtomicBool::new(true)),
            Arc::new(icons::Shown::new(icons::catalog())),
            Arc::new(AtomicU64::new(0)),
        );
        let (link, mut wire) = crate::link::test_link_open();
        state.link = Some(link.clone());
        let face = Face::new(
            "mono",
            include_bytes!("../../assets/fonts/JetBrainsMono-Regular.ttf").to_vec(),
            0,
        )
        .unwrap();
        state.fonts = Some(Rc::new(FontSet::new(vec![face]).unwrap()));
        state.size_pt = 12.0;
        // A host's list read without a drawable: the handshake needs no GPU.
        state.views_listed = true;
        state.list_viewport = Some((1170, 2532, 3.0));
        state.conn = Conn::Attaching;
        state.redialing = true;
        state.answer_limit_ms = 100.0;
        let started = Instant::now();
        state.start_attach();
        assert!(state.attaching);
        let outcome = loop {
            state.pool.run_until_stalled();
            if let Ok(cmd) = rx.try_recv() {
                break cmd;
            }
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "the handshake was never given up"
            );
            std::thread::sleep(Duration::from_millis(5));
            state.platform.fire_due();
        };
        assert!(started.elapsed() >= Duration::from_millis(100));
        let (_, first) = asked_on(&mut wire);
        assert!(matches!(first, Pdu::GetCodecVersion(_)), "the handshake began");
        // And went no further without its answer: its connection was let
        // go of as it was given up on, and said why.
        assert!(matches!(wire.try_recv(), Ok(crate::ssh::Out::Unanswered)));

        state.handle(outcome);
        let said = "the server did not answer the handshake within 0.1 s";
        assert_eq!(state.conn, Conn::Disconnected(said.into()));
        assert!(!state.attaching);
        assert!(state.link.is_none() && !link.is_open(), "the link is let go");
        assert!(wire.try_recv().is_err(), "closed once");
        assert!(state.redial_at.is_some() && !state.redial_lasting, "the host is dialled again");
    }

    /// The server's client `id`; this phone is 1.
    fn device(id: usize) -> thinkterm_proto::ClientId {
        thinkterm_proto::ClientId {
            hostname: format!("device-{id}"),
            username: "user".into(),
            pid: 0,
            epoch: 1,
            id,
            ssh_auth_sock: None,
        }
    }

    /// The terminal in Handoff mode, held by client `owner`.
    fn handed_to(owner: usize, generation: u64) -> codec::FrontendAccessState {
        codec::FrontendAccessState {
            mode: codec::FrontendAccessMode::Handoff,
            owner: Some(device(owner)),
            generation,
        }
    }

    /// The phone attached to tab 2 while another device holds the
    /// terminal, the lease as the handshake leaves it, the App's asks given
    /// `limit_ms` to be answered in. What is asked for the threads on
    /// attaching (the tree, the agents, the programs, the session's
    /// snapshot) is answered, so that only what is asked after waits.
    fn attached_while_another_device_holds_it(
        limit_ms: f64,
    ) -> (
        State,
        SshLink,
        tokio::sync::mpsc::UnboundedReceiver<crate::ssh::Out>,
    ) {
        attached_answering(limit_ms, |_| true)
    }

    /// The server's answer to an ask made for the threads on attaching;
    /// none to any other.
    fn threads_answer(asked: &Pdu) -> Option<Pdu> {
        Some(match asked {
            Pdu::GetThinkTermTree(_) => Pdu::ThinkTermTreeState(codec::ThinkTermTreeState {
                tree: Default::default(),
            }),
            Pdu::GetAgentStatuses(_) => {
                Pdu::GetAgentStatusesResponse(codec::GetAgentStatusesResponse { statuses: vec![] })
            }
            Pdu::GetForegroundPrograms(_) => {
                Pdu::GetForegroundProgramsResponse(codec::GetForegroundProgramsResponse {
                    programs: vec![],
                })
            }
            Pdu::GetThinkTermSessionState(_) => {
                Pdu::ThinkTermSessionState(codec::ThinkTermSessionState {
                    server_id: "server-a".into(),
                    generation: 1,
                    ..Default::default()
                })
            }
            _ => return None,
        })
    }

    /// As [`attached_while_another_device_holds_it`], with only the asks
    /// for the threads that `answered` picks answered.
    fn attached_answering(
        limit_ms: f64,
        answered: impl Fn(&Pdu) -> bool,
    ) -> (
        State,
        SshLink,
        tokio::sync::mpsc::UnboundedReceiver<crate::ssh::Out>,
    ) {
        attached_on(crate::link::test_link_open(), limit_ms, |asked| {
            threads_answer(asked).filter(|_| answered(asked))
        })
    }

    /// As [`attached_answering`], over `link` and what it puts on the wire,
    /// each ask given what `answer` has for it.
    fn attached_on(
        (link, mut wire): (
            SshLink,
            tokio::sync::mpsc::UnboundedReceiver<crate::ssh::Out>,
        ),
        limit_ms: f64,
        answer: impl Fn(&Pdu) -> Option<Pdu>,
    ) -> (
        State,
        SshLink,
        tokio::sync::mpsc::UnboundedReceiver<crate::ssh::Out>,
    ) {
        use thinkterm_web::raster::{GlyphPlatform, ScratchGeometry, TextPainter};
        struct NoPainter;
        impl GlyphPlatform for NoPainter {
            fn now_ms(&self) -> f64 {
                0.0
            }
            fn painter(&self, _: &ScratchGeometry, _: &str) -> Result<Box<dyn TextPainter>> {
                anyhow::bail!("nothing is painted here")
            }
        }
        let mut state = state();
        {
            let size = wezterm_term::TerminalSize {
                cols: 80,
                rows: 24,
                ..Default::default()
            };
            let mut lease = link.lease_mut();
            lease.me = Some(device(1));
            lease.tab_id = Some(2);
            lease.reported = Some(size);
            lease.canonical_size = Some(size);
            lease.apply_access(&handed_to(2, 1));
        }
        state.link = Some(link.clone());
        let face = Face::new(
            "mono",
            include_bytes!("../../assets/fonts/JetBrainsMono-Regular.ttf").to_vec(),
            0,
        )
        .unwrap();
        state.fonts = Some(Rc::new(FontSet::new(vec![face]).unwrap()));
        state.glyph_platform = Some(Rc::new(NoPainter));
        state.size_pt = 12.0;
        // A host's list read without a drawable: no surface is needed.
        state.views_listed = true;
        state.list_viewport = Some((1170, 2532, 3.0));
        state.answer_limit_ms = limit_ms;
        state.conn = Conn::Attaching;
        let mut reply = attached();
        reply.dims.cols = 80;
        reply.dims.viewport_rows = 24;
        // Include the pane acknowledgement the real handshake receives.
        link.check_pane(reply.pane_id);
        let (serial, _) = asked_on(&mut wire);
        answer_dimensions(&link, serial, reply.pane_id);
        state.on_attached(state.link_serial, Ok(reply));
        assert_eq!(state.conn, Conn::Ready);
        let mut threads_asked = false;
        // Each answer brings the next ask.
        loop {
            state.pool.run_until_stalled();
            let mut fed = false;
            while let Ok(out) = wire.try_recv() {
                let crate::ssh::Out::Bytes(bytes, _) = out else {
                    panic!("let go of on attaching")
                };
                let asked = Pdu::decode(bytes.as_slice()).unwrap();
                threads_asked |= matches!(asked.pdu, Pdu::GetThinkTermTree(_));
                // Left unanswered: what is asked after the threads, which
                // waits on no limit, and what `answer` passes over.
                let Some(answer) = answer(&asked.pdu) else {
                    continue;
                };
                let mut bytes = vec![];
                answer.encode(&mut bytes, asked.serial).unwrap();
                link.feed(&bytes).unwrap();
                fed = true;
            }
            if !fed {
                break;
            }
        }
        assert!(threads_asked, "the threads are asked for on attaching");
        (state, link, wire)
    }

    /// The take-over card's state; none without the card.
    fn card(state: &State) -> Option<&'static str> {
        state
            .app
            .as_ref()
            .unwrap()
            .status_view()
            .card
            .map(|card| card.state)
    }

    /// The request for the terminal on the wire, of those asked since the
    /// wire was last read: its serial.
    fn claim_asked(wire: &mut tokio::sync::mpsc::UnboundedReceiver<crate::ssh::Out>) -> u64 {
        loop {
            let (serial, asked) = asked_on(wire);
            if matches!(asked, Pdu::ClaimClientViewport(_)) {
                return serial;
            }
        }
    }

    /// A press on "take over" the server leaves unanswered, the connection
    /// staying up: the card is not left at "taking", its button off, for
    /// as long. At the limit the connection is let go of, as a handshake
    /// left unanswered is, and made again; the card comes back with it.
    #[test]
    #[ignore = "requires a native GPU adapter"]
    fn a_take_over_left_unanswered_lets_the_link_go_and_dials_again() {
        let (mut state, link, mut wire) = attached_while_another_device_holds_it(100.0);
        assert_eq!(card(&state), Some("busy"));
        let pressed = Instant::now();
        state.handle(Cmd::TakeOver);
        state.pool.run_until_stalled();
        assert_eq!(card(&state), Some("taking"));
        claim_asked(&mut wire);
        let last = loop {
            match wire.try_recv() {
                Ok(crate::ssh::Out::Bytes(..)) => continue,
                Ok(last) => break last,
                Err(_) => {}
            }
            assert!(
                pressed.elapsed() < Duration::from_secs(10),
                "the request was never given up"
            );
            fire_after(&mut state, Duration::from_millis(5));
        };
        assert!(pressed.elapsed() >= Duration::from_millis(100));
        // Let go of, and said why: one over QUIC counts against QUIC.
        assert!(matches!(last, crate::ssh::Out::Unanswered));
        assert!(!link.is_open());
        assert_eq!(card(&state), None, "no card while the connection is down");
        let said = state.app.as_ref().unwrap().status_view().summary;
        assert!(
            said.contains("the server did not answer the request for the terminal within 0.1 s"),
            "{said}"
        );
    }

    /// The asks for the threads on attaching, the session's snapshot left
    /// unanswered on a connection that stays up: the sidebar's rows would
    /// wait for it, with nothing to ask again. At the limit the connection
    /// is let go of, as one whose handshake goes unanswered is, and the
    /// App says why.
    #[test]
    #[ignore = "requires a native GPU adapter"]
    fn threads_left_unanswered_let_the_link_go() {
        let began = Instant::now();
        let (mut state, link, mut wire) = attached_answering(100.0, |asked| {
            !matches!(asked, Pdu::GetThinkTermSessionState(_))
        });
        loop {
            match wire.try_recv() {
                Ok(crate::ssh::Out::Unanswered) => break,
                Ok(_) => continue,
                Err(_) => {}
            }
            assert!(
                began.elapsed() < Duration::from_secs(10),
                "the threads were never given up"
            );
            fire_after(&mut state, Duration::from_millis(5));
        }
        assert!(began.elapsed() >= Duration::from_millis(100));
        assert!(!link.is_open());
        let app = state.app.as_ref().unwrap();
        assert_eq!(
            app.lost_because().as_deref(),
            Some("the server did not answer the request for its threads within 0.1 s")
        );
    }

    /// A connection lost and made anew, each time to go again before the
    /// App is back on it: what is said is why it goes now, not how the first
    /// went. A Windows computer that was started anew has no session server
    /// until ThinkTerm is opened there.
    #[test]
    #[ignore = "requires a native GPU adapter"]
    fn what_ends_a_new_try_is_what_is_said_of_a_lost_connection() {
        let (mut state, link, _wire) = attached_on(
            crate::link::test_link_that_redials(),
            15_000.0,
            threads_answer,
        );
        let app = state.app.clone().unwrap();
        link.closed("the remote command ended".into());
        assert_eq!(
            app.lost_because().as_deref(),
            Some("the remote command ended")
        );
        // Heard of the one that is gone, before any new try: no news.
        app.on_close("closed".into());
        assert_eq!(
            app.lost_because().as_deref(),
            Some("the remote command ended")
        );

        fire_after(&mut state, Duration::from_millis(5));
        link.opened(None);
        state.pool.run_until_stalled();
        link.closed(crate::ssh::NO_SERVER.into());
        state.pool.run_until_stalled();
        assert!(!app.connected());
        assert_eq!(app.lost_because().as_deref(), Some(crate::ssh::NO_SERVER));
        let said = app.status_view().summary;
        assert!(said.contains(crate::ssh::NO_SERVER), "{said}");
    }

    #[test]
    #[ignore = "requires a native GPU adapter"]
    fn returning_to_an_attached_host_replaces_its_long_wait_once() {
        let (mut state, link, _wire) = attached_on(
            crate::link::test_link_that_redials(),
            15_000.0,
            threads_answer,
        );
        state.handle(Cmd::SetShown(false));
        state.handle(Cmd::ListViews(false, None));
        link.closed("lost".into());
        for (i, seconds) in [0, 1, 2, 4, 8, 15].into_iter().enumerate() {
            state.platform.advance_timeouts(Duration::from_secs(seconds));
            state.pool.run_until_stalled();
            assert!(link.is_dial(i as u64 + 1), "retry after {seconds} s");
            link.closed("timed out".into());
            state.pool.run_until_stalled();
        }
        state.platform.advance_timeouts(Duration::from_secs(16));
        state.pool.run_until_stalled();
        assert!(link.is_dial(6), "the unattended host now waits 30 s");
        state.handle(Cmd::ListViews(true, None));
        state.platform.fire_due();
        state.pool.run_until_stalled();
        assert!(link.is_dial(7), "opening the list must not wait");
        state.platform.advance_timeouts(Duration::from_secs(30));
        state.pool.run_until_stalled();
        assert!(link.is_dial(7), "the superseded timer cannot dial again");
    }

    /// A listing of one pane, `size` large.
    fn one_pane_listed(size: wezterm_term::TerminalSize) -> Pdu {
        use thinkterm_proto::layout::{PaneEntry, PaneNode};
        Pdu::ListPanesResponse(codec::ListPanesResponse {
            tabs: vec![PaneNode::Leaf(PaneEntry {
                window_id: 3,
                tab_id: 2,
                pane_id: 1,
                title: String::new(),
                size,
                working_dir: None,
                is_active_pane: true,
                is_zoomed_pane: false,
                alt_screen: false,
                workspace: String::new(),
                cursor_pos: Default::default(),
                physical_top: 0,
                top_row: 0,
                left_col: 0,
                tty_name: None,
            })],
            tab_titles: vec![String::new()],
            window_titles: Default::default(),
            pane_labels: Default::default(),
            pane_machines: Default::default(),
            pane_pages: Default::default(),
        })
    }

    /// The phone presses the gap it drew, even before a resize is acknowledged.
    #[test]
    #[ignore = "requires a native GPU adapter"]
    fn a_divider_drag_starts_from_the_pending_grid() {
        use thinkterm_proto::layout::PaneNode;
        use thinkterm_proto::split::{SplitDirection, SplitDirectionAndSize};
        let size = wezterm_term::TerminalSize { cols: 40, rows: 24, ..Default::default() };
        let (mut state, link, _wire) = attached_on(
            crate::link::test_link_open(),
            15_000.0,
            |asked| match asked {
                Pdu::ListPanes(_) => {
                    let Pdu::ListPanesResponse(mut list) = one_pane_listed(size) else { unreachable!() };
                    let PaneNode::Leaf(left) = list.tabs.pop().unwrap() else { unreachable!() };
                    let mut right = left.clone();
                    right.pane_id = 2;
                    right.left_col = size.cols + 1;
                    right.is_active_pane = false;
                    list.tabs.push(PaneNode::Split {
                        left: Box::new(PaneNode::Leaf(left)),
                        right: Box::new(PaneNode::Leaf(right)),
                        node: SplitDirectionAndSize { direction: SplitDirection::Horizontal, first: size, second: size },
                    });
                    Some(Pdu::ListPanesResponse(list))
                }
                _ => threads_answer(asked),
            },
        );
        link.lease_mut().apply_access(&handed_to(1, 2));
        let app = state.app.clone().unwrap();
        state.platform.set_viewport(2400, 1200, 2.0);
        app.resize();
        let grid: serde_json::Value = serde_json::from_str(&app.layout_view()).unwrap();
        let col = grid["dividers"][0]["col"].as_u64().unwrap() as usize;
        assert_ne!(col, size.cols);
        let cell = grid["cell"][0].as_f64().unwrap();
        let x = grid["pad"][0].as_f64().unwrap() + (col as f64 + 0.5) * cell;
        let y = grid["pad"][1].as_f64().unwrap() + 5.5 * grid["cell"][1].as_f64().unwrap();
        for (kind, at) in [("down", x), ("move", x + 2.0 * cell)] {
            state.handle(Cmd::Pointer { kind: kind.into(), x: at, y });
        }
        assert_eq!(link.lease().native[0].frame.cols, col + 2);
    }

    /// The push of that pane, with a word its program wrote in its first row.
    fn one_pane_drawn(size: wezterm_term::TerminalSize, seqno: usize) -> Pdu {
        let word = wezterm_term::Line::from_text("ready", &Default::default(), seqno, None);
        Pdu::GetPaneRenderChangesResponse(codec::GetPaneRenderChangesResponse {
            pane_id: 1,
            mouse_grabbed: false,
            alt_screen: false,
            keyboard_encoding: Default::default(),
            bracketed_paste: false,
            cursor_position: Default::default(),
            dimensions: thinkterm_proto::RenderableDimensions {
                cols: size.cols,
                viewport_rows: size.rows,
                scrollback_rows: size.rows,
                pixel_width: size.pixel_width,
                pixel_height: size.pixel_height,
                dpi: size.dpi,
                ..Default::default()
            },
            dirty_lines: vec![],
            title: String::new(),
            working_dir: None,
            bonus_lines: vec![(0, word)].into(),
            input_serial: None,
            seqno,
        })
    }

    fn told(link: &SshLink, serial: u64, pdu: Pdu) {
        let mut bytes = vec![];
        pdu.encode(&mut bytes, serial).unwrap();
        link.feed(&bytes).unwrap();
    }

    #[test]
    #[ignore = "requires a native GPU adapter"]
    fn a_listing_sent_before_hiding_does_not_replace_the_refresh_on_return() {
        let listing = || one_pane_listed(wezterm_term::TerminalSize {
            cols: 80, rows: 24, ..Default::default()
        });
        let (mut state, link, mut wire) = attached_on(
            crate::link::test_link_open(),
            15_000.0,
            |asked| match asked {
                Pdu::ListPanes(_) => Some(listing()),
                _ => threads_answer(asked),
            },
        );
        state.refresh_layout();
        state.pool.run_until_stalled();
        let (serial, request) = asked_on(&mut wire);
        assert!(matches!(request, Pdu::ListPanes(_)));
        state.handle(Cmd::SetShown(false));
        state.handle(Cmd::ListViews(false, None));
        told(&link, 0, Pdu::TabTitleChanged(codec::TabTitleChanged { tab_id: 2, title: "example".into() }));
        state.handle(Cmd::ListViews(true, None));
        state.pool.run_until_stalled();
        assert!(wire.try_recv().is_err(), "only one listing in flight");
        told(&link, serial, listing());
        state.pool.run_until_stalled();
        let (next, request) = asked_on(&mut wire);
        assert!(matches!(request, Pdu::ListPanes(_)));
        assert_ne!(serial, next);
    }

    #[test]
    #[ignore = "requires a native GPU adapter"]
    fn a_hidden_host_forgets_the_removed_panes_program_without_a_listing() {
        use thinkterm_proto::layout::{PaneNode, PaneStackEntry};
        let (mut state, link, _wire) = attached_on(
            crate::link::test_link_open(),
            15_000.0,
            |asked| match asked {
                Pdu::ListPanes(_) => {
                    let size = wezterm_term::TerminalSize { cols: 80, rows: 24, ..Default::default() };
                    let Pdu::ListPanesResponse(mut list) = one_pane_listed(size) else { unreachable!() };
                    let PaneNode::Leaf(first) = list.tabs.pop().unwrap() else { unreachable!() };
                    let mut other = first.clone();
                    other.pane_id = 9;
                    other.is_active_pane = false;
                    list.tabs.push(PaneNode::Stack(PaneStackEntry {
                        active: 0, panes: vec![first, other], pane_stack_id: Some(5),
                    }));
                    Some(Pdu::ListPanesResponse(list))
                }
                _ => threads_answer(asked),
            },
        );
        state.handle(Cmd::SetShown(false));
        state.handle(Cmd::ListViews(false, None));
        let app = state.app.as_ref().unwrap();
        app.set_tab_icons(&serde_json::json!({
            "terminal": "terminal",
            "cards": [
                { "id": "terminal", "circle": "#333333", "glyph": "#ffffff", "svg": "<svg/>", "programs": [], "agents": [] },
                { "id": "editor", "circle": "#22aa44", "glyph": "#ffffff", "svg": "<svg/>", "programs": ["vim"], "agents": [] }
            ]
        }).to_string()).unwrap();
        for pane_id in [1, 9] {
            told(&link, 0, Pdu::ForegroundProgramChanged(codec::ForegroundProgramChanged {
                pane_id,
                program: Some(thinkterm_proto::ForegroundProgram {
                    executable: "vim".into(), runs: None, task: None,
                }),
            }));
        }
        let icons = || app.panes_view().panes[0].members.iter()
            .map(|pane| pane.icon.clone().unwrap()).collect::<Vec<_>>();
        assert_eq!(icons(), ["editor", "editor"]);
        told(&link, 0, Pdu::PaneRemoved(codec::PaneRemoved { pane_id: 9 }));
        // The layout is still the old one until the host is shown again.
        assert_eq!(icons(), ["editor", "terminal"]);
    }

    #[test]
    #[ignore = "requires a native GPU adapter"]
    fn a_hidden_title_push_keeps_notifications_current_but_waits_to_list_panes() {
        for show in [Cmd::SetShown(true), Cmd::ListViews(true, None)] {
            let (mut state, link, mut wire) = attached_on(
                crate::link::test_link_open(),
                15_000.0,
                |asked| match asked {
                    Pdu::ListPanes(_) => Some(one_pane_listed(wezterm_term::TerminalSize {
                        cols: 80, rows: 24, ..Default::default()
                    })),
                    _ => threads_answer(asked),
                },
            );
            let push = || told(&link, 0, Pdu::TabTitleChanged(codec::TabTitleChanged {
                tab_id: 2, title: "example".into(),
            }));
            // Both a timer already scheduled and pushes received later.
            push();
            state.handle(Cmd::SetShown(false));
            state.handle(Cmd::ListViews(false, None));
            push();
            fire_after(&mut state, Duration::from_millis(180));
            let mut counts = || {
                let mut layouts = 0;
                let mut sessions = 0;
                while let Ok(crate::ssh::Out::Bytes(bytes, _)) = wire.try_recv() {
                    match Pdu::decode(bytes.as_slice()).unwrap().pdu {
                        Pdu::ListPanes(_) => layouts += 1,
                        Pdu::GetThinkTermSessionState(_) => sessions += 1,
                        _ => {}
                    }
                }
                (layouts, sessions)
            };
            assert_eq!(counts(), (0, 1));
            state.handle(show);
            state.pool.run_until_stalled();
            assert_eq!(counts(), (1, 0));
        }
    }

    /// A program that writes nothing as its pane is resized brings no push
    /// of the new size: the listing alone says it, and the pane is asked
    /// after, once. Drawn by the size it had, a pane made shorter showed the
    /// foot of the taller one: nothing at all.
    #[test]
    #[ignore = "requires a native GPU adapter"]
    fn a_pane_resized_without_a_word_is_asked_after() {
        let size = |rows| wezterm_term::TerminalSize {
            cols: 80,
            rows,
            ..Default::default()
        };
        let (mut state, link, mut wire) = attached_on(
            crate::link::test_link_open(),
            15_000.0,
            |asked| match asked {
                Pdu::ListPanes(_) => Some(one_pane_listed(size(24))),
                _ => threads_answer(asked),
            },
        );
        let app = state.app.clone().unwrap();
        // How often the pane is asked after, listed with `rows`.
        let mut asked_after = |rows: usize| {
            let mut times = 0;
            app.refresh_layout();
            loop {
                state.pool.run_until_stalled();
                let mut answers = vec![];
                while let Ok(crate::ssh::Out::Bytes(bytes, _)) = wire.try_recv() {
                    let asked = Pdu::decode(bytes.as_slice()).unwrap();
                    match asked.pdu {
                        Pdu::ListPanes(_) => {
                            answers.push((asked.serial, one_pane_listed(size(rows))))
                        }
                        Pdu::GetPaneRenderChanges(_) => {
                            times += 1;
                            let there = codec::LivenessResponse {
                                pane_id: 1,
                                is_alive: true,
                            };
                            answers.push((asked.serial, Pdu::LivenessResponse(there)));
                        }
                        _ => {}
                    }
                }
                if answers.is_empty() {
                    return times;
                }
                for (serial, answer) in answers {
                    told(&link, serial, answer);
                }
            }
        };
        assert_eq!(asked_after(24), 0, "it is as its session has it");
        assert_eq!(asked_after(12), 1);
        assert_eq!(asked_after(12), 0, "the push is still on its way");
        told(&link, 0, one_pane_drawn(size(12), 1));
        assert_eq!(asked_after(12), 0, "its push has come");
        assert_eq!(asked_after(30), 1, "a taller one as well");
        assert_eq!(asked_after(20), 1, "a different size before the push");
        assert_eq!(asked_after(20), 0, "one request for the new size");
    }

    /// Made shorter by this phone, the pane goes on showing what it holds,
    /// as it will be, until the push of its new size has come: over a slow
    /// connection that is later than the server is given to agree.
    #[test]
    #[ignore = "requires a native GPU adapter"]
    fn a_pane_made_shorter_without_a_word_stays_drawn() {
        let mut size = wezterm_term::TerminalSize {
            cols: 80,
            rows: 24,
            ..Default::default()
        };
        let (mut state, link, mut wire) = attached_on(
            crate::link::test_link_open(),
            15_000.0,
            |asked| match asked {
                Pdu::ListPanes(_) => Some(one_pane_listed(size)),
                _ => threads_answer(asked),
            },
        );
        link.lease_mut().apply_access(&handed_to(1, 2));
        told(&link, 0, one_pane_drawn(size, 1));
        state.pool.run_until_stalled();
        let app = state.app.clone().unwrap();
        let shown = || app.screen_text().unwrap();
        assert!(shown().text.contains("ready"));

        state.platform.set_viewport(1170, 700, 3.0);
        app.resize();
        for (waited, still) in [(0, "resized"), (1_700, "its push is late")] {
            std::thread::sleep(Duration::from_millis(waited));
            app.refresh_layout();
            state.pool.run_until_stalled();
            while let Ok(crate::ssh::Out::Bytes(bytes, _)) = wire.try_recv() {
                let asked = Pdu::decode(bytes.as_slice()).unwrap();
                let answer = match asked.pdu {
                    // The server makes the pane what this phone asks for.
                    Pdu::SetClientViewport(codec::SetClientViewport {
                        viewport: codec::ClientViewport::Native { size: whole, panes },
                        ..
                    }) => {
                        size = panes[0].size;
                        Pdu::ClientViewportState(codec::ClientViewportState {
                            tab_id: 2,
                            owner: Some(device(1)),
                            canonical_size: whole,
                            view: None,
                            generation: 2,
                            access: handed_to(1, 2),
                        })
                    }
                    Pdu::ListPanes(_) => one_pane_listed(size),
                    _ => continue,
                };
                told(&link, asked.serial, answer);
                state.pool.run_until_stalled();
            }
            assert!(size.rows < 24, "{size:?}");
            assert_eq!(shown().rows, size.rows);
            assert!(shown().text.contains("ready"), "{still}");
        }
        told(&link, 0, one_pane_drawn(size, 2));
        state.pool.run_until_stalled();
        assert!(shown().text.contains("ready"));
    }

    /// The control: all of them answered, what is asked after them (left
    /// unanswered here) waits on no limit, and the connection stays.
    #[test]
    #[ignore = "requires a native GPU adapter"]
    fn threads_answered_keep_the_link() {
        let (mut state, link, mut wire) = attached_while_another_device_holds_it(100.0);
        let attached = Instant::now();
        while attached.elapsed() < Duration::from_millis(400) {
            fire_after(&mut state, Duration::from_millis(5));
        }
        while let Ok(out) = wire.try_recv() {
            let let_go = matches!(out, crate::ssh::Out::Unanswered | crate::ssh::Out::Close);
            assert!(!let_go, "let go of");
        }
        assert!(link.is_open());
        assert!(state.app.as_ref().unwrap().connected());
    }

    /// The initial thread list answered; the next ListPanes never did.
    /// A stream of pings does not mean this terminal can be used.
    #[test]
    #[ignore = "requires a native GPU adapter"]
    fn the_dot_expires_before_the_unanswered_terminal_is_redialled() {
        let _recording = crate::performance::tests::recording_session();
        let history = Arc::new(network::Network::default());
        network::bind_core(history.clone());
        network::begin_dial();
        let (mut state, link, mut wire) = attached_while_another_device_holds_it(15_000.0);
        history.take(true);
        let (tx, rx) = std::sync::mpsc::channel();
        state.notify = Arc::new(QuietNotify { changes: Arc::default(), publications: Some(tx) });
        let now = Instant::now();
        state.check_session(now);
        assert!(state.check.ready);
        let mut ping = Vec::new();
        Pdu::Ping(codec::Ping {}).encode(&mut ping, 0).unwrap();
        for sec in 1..=15 {
            link.feed(&ping).unwrap();
            assert!(matches!(asked_on(&mut wire), (0, Pdu::Pong(_))));
            state.check_session(now + Duration::from_secs(sec));
            state.report_link();
            assert_eq!(state.check.ready, sec < 5);
            assert_eq!(state.link_down, sec == 15);
        }
        assert!(!link.is_open());
        assert!(matches!(wire.try_recv(), Ok(crate::ssh::Out::Unanswered)));
        let events: Vec<_> = rx.try_iter().filter(|(k, _)| k == "ready" || k == "link").collect();
        assert_eq!(events, vec![
            ("ready".into(), "true".into()),
            ("ready".into(), "false".into()),
            ("link".into(), "down".into()),
        ]);
        let sample: serde_json::Value = serde_json::from_str(&history.take(false)).unwrap();
        assert_eq!(sample["timeouts"], 1);
        assert_eq!(sample["replies"], 0);
        let events = sample["events"].as_array().unwrap();
        assert!(events.iter().any(|e| e["detail"] == "mux_wait"));
        assert!(events.iter().any(|e| e["detail"] == "no_reply"));
    }

    #[test]
    #[ignore = "requires a native GPU adapter"]
    fn the_visible_chat_needs_history_but_a_lost_chat_does_not_drop_the_terminal() {
        use thinkterm_agent_chat::Ev;
        let _recording = crate::performance::tests::recording_session();
        let history = Arc::new(network::Network::default());
        network::bind_core(history.clone());
        let (mut state, link, _wire) = attached_while_another_device_holds_it(15_000.0);
        link.lease_mut().server_id = Some("server-a".into());
        let now = Instant::now();
        state.check_session(now);
        assert!(state.check.ready);
        state.chat_cmd(ChatCmd::Open { pane: 1, agent: "pi".into(), subscription: Some(1) });
        state.check_session(now);
        assert!(!state.check.ready);
        let generation = state.chat.as_ref().unwrap().generation;
        let deliver = |state: &mut State, event: Ev| {
            let line = serde_json::to_string(&event).unwrap();
            state.on_net(state.link_serial, 0, Net::ChatLine { generation, line });
            state.check_session(now);
        };
        deliver(&mut state, Ev::Hello { protocol: 3, agent: "pi".into(), title: None, guessed: false });
        assert!(!state.check.ready);
        deliver(&mut state, Ev::History { reset: true, items: vec![], more: false });
        assert!(state.check.ready);
        state.chat_ended(false, "channel closed");
        state.check_session(now);
        assert!(!state.check.ready && link.is_open());
        state.chat_cmd(ChatCmd::Close);
        state.check_session(now);
        assert!(state.check.ready);
        let sample: serde_json::Value = serde_json::from_str(&history.take(false)).unwrap();
        let events = sample["events"].as_array().unwrap();
        assert!(events.iter().any(|e| e["detail"] == "chat_wait"));
        assert!(events.iter().any(|e| e["kind"] == "chat_ready" && e["duration_ms"].is_number()));
        assert!(events.iter().any(|e| e["kind"] == "chat_failed" && e["detail"] == "closed"));
        assert_eq!(sample["timeouts"], 0);
    }

    #[test]
    #[ignore = "requires a native GPU adapter"]
    fn a_stalled_chat_receipt_cannot_hide_behind_a_responsive_terminal() {
        check_receipt_probe(false);
    }

    #[test]
    #[ignore = "requires a native GPU adapter"]
    fn a_stalled_chat_receipt_is_probed_even_if_the_terminal_went_quiet_first() {
        check_receipt_probe(true);
    }

    fn check_receipt_probe(quiet: bool) {
        use crate::ssh::Out;
        use thinkterm_agent_chat::Ev;
        let (mut state, link, mut wire) = attached_while_another_device_holds_it(15_000.0);
        link.lease_mut().server_id = Some("server-a".into());
        state.chat_cmd(ChatCmd::Open { pane: 1, agent: "soul".into(), subscription: Some(1) });
        let generation = state.chat.as_ref().unwrap().generation;
        let deliver = |state: &mut State, event: Ev| {
            let line = serde_json::to_string(&event).unwrap();
            state.on_net(state.link_serial, 0, Net::ChatLine { generation, line });
        };
        deliver(&mut state, Ev::Binding { id: "session".into(), session_key: Some("session".into()) });
        deliver(&mut state, Ev::Hello { protocol: 3, agent: "soul".into(), title: None, guessed: false });
        deliver(&mut state, Ev::History { reset: true, items: vec![], more: false });
        state.chat_submit("one".into(), 1, Some("session".into()), "test".into(), vec![]);
        let now = Instant::now();
        let due = now + Duration::from_millis(1);
        state.pending_submission.as_mut().unwrap().sent = due - READY_FOR;
        state.check_session(now);
        assert!(state.check.ready);
        assert_eq!(state.check.next, Some(due));
        let sent = std::iter::from_fn(|| wire.try_recv().ok()).filter(|m| matches!(m, Out::ChatLine { .. }));
        assert_eq!(sent.count(), 1);
        let check = if quiet {
            link.recheck_terminal();
            state.check_session(now);
            assert!(!state.check.ready);
            // The first listing may already have left a request pending.
            if wire.is_empty() { link.check_pane(1); }
            Some(asked_on(&mut wire))
        } else {
            None
        };
        state.check_session(due);
        assert!(!state.check.ready && link.is_open());
        assert!(matches!(wire.try_recv(), Ok(Out::Probe)));
        if let Some((serial, Pdu::GetPaneRenderableDimensions(ask))) = check {
            answer_dimensions(&link, serial, ask.pane_id);
        }
        deliver(&mut state, Ev::Submission { request: "old".into(), accepted: true });
        state.check_session(due);
        assert!(!state.check.ready);
        assert!(wire.try_recv().is_err(), "no second probe or automatic resend");
        deliver(&mut state, Ev::Submission { request: "one".into(), accepted: true });
        state.check_session(due);
        assert!(state.check.ready);
    }

    #[test]
    #[ignore = "requires a native GPU adapter"]
    fn hidden_time_cannot_expire_a_session_and_opening_a_thread_probes_it() {
        let (mut state, link, mut wire) = attached_while_another_device_holds_it(15_000.0);
        let now = Instant::now();
        state.check_session(now);
        state.platform.set_shown(false);
        state.views_listed = false;
        state.check_session(now);
        assert!(state.check.next.is_none());
        let back = now + Duration::from_secs(120);
        state.check_session(back);
        assert!(wire.try_recv().is_err());
        state.views_listed = true;
        state.check_session(back);
        assert!(link.is_open() && !state.check.ready);
        assert_eq!(state.check.next, Some(back + Duration::from_secs(15)));
        state.handle(Cmd::SideClick { kind: "thread".into(), id: Some("example".into()), flag: None });
        assert!(matches!(wire.try_recv(), Ok(crate::ssh::Out::Probe)));
    }

    /// A chat open over a connection the App gives up on (here a press
    /// on "take over" left unanswered) is cut off with it then and there,
    /// not when that connection's own end comes -- which may be after the
    /// next dial is up, and then cuts nothing. What is said meanwhile is
    /// held for the chat's next opening, not sent under this one's on the
    /// new connection, where nothing reads it.
    #[test]
    #[ignore = "requires a native GPU adapter"]
    fn a_chat_is_cut_off_as_the_app_gives_up_on_its_connection() {
        use thinkterm_agent_chat::Ev;
        let (mut state, link, mut wire) = attached_while_another_device_holds_it(100.0);
        link.lease_mut().server_id = Some("server-a".into());
        state.chat_cmd(ChatCmd::Open {
            pane: 1,
            agent: "pi".into(),
            subscription: Some(1),
        });
        let generation = state.chat.as_ref().unwrap().generation;
        let hello = Ev::Hello {
            protocol: 3,
            agent: "pi".into(),
            title: None,
            guessed: false,
        };
        let line = serde_json::to_string(&hello).unwrap();
        state.on_net(state.link_serial, 0, Net::ChatLine { generation, line });
        assert!(state.chat.as_ref().unwrap().model.connected());
        state.report_link();

        let pressed = Instant::now();
        state.handle(Cmd::TakeOver);
        state.pool.run_until_stalled();
        loop {
            match wire.try_recv() {
                Ok(crate::ssh::Out::Unanswered) => break,
                Ok(_) => continue,
                Err(_) => {}
            }
            assert!(
                pressed.elapsed() < Duration::from_secs(10),
                "the request was never given up"
            );
            fire_after(&mut state, Duration::from_millis(5));
        }
        state.report_link();
        assert!(
            !state.chat.as_ref().unwrap().model.connected(),
            "cut off with its connection"
        );

        // The next dial is up before the one given up on has ended.
        let (dial, mut next) = crate::link::test_dial(&link);
        state.on_net(
            state.link_serial,
            dial,
            Net::Connected {
                via: None,
                quic: None,
                windows: false,
            },
        );
        state.chat_say("are you there?".into(), vec![]);
        while let Ok(out) = next.try_recv() {
            assert!(
                !matches!(out, crate::ssh::Out::ChatLine { .. }),
                "held, not sent"
            );
        }
        // Its end, come late, cuts nothing more.
        state.on_net(
            state.link_serial,
            0,
            Net::Closed("closed by the client".into()),
        );
        assert!(link.is_open());
    }

    /// The control: answered in time, the terminal is this phone's, and
    /// the connection stays.
    #[test]
    #[ignore = "requires a native GPU adapter"]
    fn a_take_over_answered_in_time_takes_the_terminal() {
        let (mut state, link, mut wire) = attached_while_another_device_holds_it(100.0);
        state.handle(Cmd::TakeOver);
        state.pool.run_until_stalled();
        assert_eq!(card(&state), Some("taking"));
        let serial = claim_asked(&mut wire);
        let mut answer = vec![];
        Pdu::ClientViewportState(codec::ClientViewportState {
            tab_id: 2,
            owner: Some(device(1)),
            canonical_size: wezterm_term::TerminalSize {
                cols: 80,
                rows: 24,
                ..Default::default()
            },
            view: None,
            generation: 2,
            access: handed_to(1, 2),
        })
        .encode(&mut answer, serial)
        .unwrap();
        link.feed(&answer).unwrap();
        state.pool.run_until_stalled();
        assert_eq!(
            card(&state),
            None,
            "the card goes: this phone holds the terminal"
        );
        assert!(link.lease().owns_viewport());
        // Past the limit, nothing gives the connection up.
        fire_after(&mut state, Duration::from_millis(250));
        assert!(link.is_open());
        while let Ok(out) = wire.try_recv() {
            assert!(
                matches!(out, crate::ssh::Out::Bytes(..)),
                "the connection stays"
            );
        }
    }

    /// What the shell was told under "via", in order.
    struct ViaNotify(Arc<Mutex<Vec<String>>>);

    impl Notify for ViaNotify {
        fn on_frame_needed(&self) {}
        fn on_status(&self, _: String) {}
        fn on_log(&self, _: String) {}
        fn on_title(&self, _: String) {}
        fn on_change(&self) {}
        fn on_clipboard(&self, _: String) {}
        fn on_focus_input(&self) {}
        fn on_ime_anchor(&self, _: f64, _: f64, _: f64, _: f64) {}
        fn on_host_key_required(&self, _: String, _: String, _: bool, _: String) {}
        fn on_host_key_changed(&self, _: String, _: String, _: String, _: bool) {}
        fn on_published(&self, key: String, value: String) {
            if key == "via" {
                self.0.lock().unwrap().push(value);
            }
        }
        fn on_bell(&self) {}
        fn on_preview(&self, _: u32, _: String) {}
    }

    #[test]
    fn the_address_gone_through_is_told_as_it_changes() {
        let told = Arc::new(Mutex::new(Vec::new()));
        let (tx, _) = std::sync::mpsc::channel();
        let mut state = State::new(
            tx,
            Box::new(ViaNotify(Arc::clone(&told))),
            Arc::new(Mutex::new(Published::default())),
            Arc::new(AtomicBool::new(true)),
            Arc::new(icons::Shown::new(icons::catalog())),
            Arc::new(AtomicU64::new(0)),
        );
        let serial = state.link_serial;
        let link = crate::link::test_link();
        state.link = Some(link.clone());
        let (first, _) = link.begin_dial();
        let lan = Net::Connected {
            via: Some("192.168.1.10".into()),
            quic: None,
            windows: false,
        };
        state.handle(Cmd::Net {
            serial,
            dial: first,
            net: lan,
        });
        // Down: none until it is back.
        state.handle(Cmd::Net { serial, dial: first, net: Net::Closed("gone".into()) });
        // The App's own redial leaves the status as it was; through another
        // of the host's addresses, the shell hears of it all the same.
        let (second, _) = link.begin_dial();
        let public = || Net::Connected {
            via: Some("203.0.113.7:2222".into()),
            quic: Some(crate::quic::Path::System),
            windows: false,
        };
        state.handle(Cmd::Net {
            serial,
            dial: second,
            net: public(),
        });
        state.handle(Cmd::Net {
            serial,
            dial: second,
            net: public(),
        });
        // Ended by the person: its close never comes through, the label goes.
        state.disconnect();
        state.handle(Cmd::Net { serial, dial: second, net: Net::Closed("ended".into()) });
        assert_eq!(*told.lock().unwrap(), vec!["192.168.1.10", "", "203.0.113.7:2222", ""]);
    }

    #[test]
    fn a_connection_let_go_of_takes_its_way_with_it_unless_one_since_is_up() {
        let told = Arc::new(Mutex::new(Vec::new()));
        let (tx, _) = std::sync::mpsc::channel();
        let mut state = State::new(
            tx,
            Box::new(ViaNotify(Arc::clone(&told))),
            Arc::new(Mutex::new(Published::default())),
            Arc::new(AtomicBool::new(true)),
            Arc::new(icons::Shown::new(icons::catalog())),
            Arc::new(AtomicU64::new(0)),
        );
        let serial = state.link_serial;
        let link = crate::link::test_link();
        state.link = Some(link.clone());
        let up = |via: &str| Net::Connected {
            via: Some(via.into()),
            quic: Some(crate::quic::Path::System),
            windows: false,
        };
        let (first, _) = link.begin_dial();
        state.handle(Cmd::Net { serial, dial: first, net: up("192.0.2.10") });
        // Given up on by the App: its close comes after it was let go of.
        link.shutdown();
        state.handle(Cmd::Net { serial, dial: first, net: Net::Closed("closed by the client".into()) });
        assert!(!state.quic, "nor over QUIC");
        // Up again, then let go of with the next dial up before its close
        // comes: that close is not the one up now's.
        let (second, _) = link.begin_dial();
        state.handle(Cmd::Net { serial, dial: second, net: up("192.0.2.20") });
        link.shutdown();
        let (third, _) = link.begin_dial();
        state.handle(Cmd::Net { serial, dial: third, net: up("192.0.2.30") });
        state.handle(Cmd::Net { serial, dial: second, net: Net::Closed("closed by the client".into()) });
        assert!(state.quic);
        assert_eq!(*told.lock().unwrap(), vec!["192.0.2.10", "", "192.0.2.20", "192.0.2.30"]);
    }

    /// An upload's word for the shell (`Core::upload_status`), as it
    /// stands.
    fn upload_now(state: &State, id: u64) -> crate::UploadStatus {
        state.published.lock().unwrap().uploads.get(&id).cloned().expect("the upload is known")
    }

    /// Begin upload `id` as the shell does (`Core::upload_file`), and see
    /// it go out on `wire`.
    fn upload_on(state: &mut State, wire: &mut tokio::sync::mpsc::UnboundedReceiver<crate::ssh::Out>, id: u64) {
        let status = crate::UploadStatus { total: 10, ..Default::default() };
        state.published.lock().unwrap().uploads.insert(id, status);
        state.ssh.get_or_insert_with(quic_params);
        state.handle(Cmd::UploadFor(id));
        state.handle(Cmd::Upload { draft: false, id, name: "notes.txt".into(), path: "/nonexistent/notes.txt".into() });
        assert!(matches!(wire.try_recv(), Ok(crate::ssh::Out::Upload { id: sent, .. }) if sent == id));
    }

    #[test]
    fn the_terminal_folder_comes_from_the_pane_and_connection_asked() {
        use crate::ssh::Out;
        let mut state = state();
        let mut wire = chat_link(&mut state);
        let link = state.link.clone().unwrap();
        let reply = |pane_id| Pdu::GetPaneWorkingDirectoryResponse(codec::GetPaneWorkingDirectoryResponse {
            pane_id, directory: Some("/work".into()),
        });
        for (n, answer, expected) in [
            (1, reply(7), Some("/work")),
            (2, reply(8), None),
            (3, Pdu::ErrorResponse(codec::ErrorResponse { reason: "invalid PDU".into() }), None),
        ] {
            state.ask_terminal_folder(n, Some(7));
            let (serial, asked) = asked_on(&mut wire);
            assert!(matches!(asked, Pdu::GetPaneWorkingDirectory(r) if r.pane_id == 7 && r.server_id == "server-a"));
            let Ok(Out::Files(Ask::Terminal { request, mut folder })) = wire.try_recv() else { panic!() };
            assert_eq!(request, n);
            told(&link, serial, answer);
            state.pool.run_until_stalled();
            assert_eq!(folder.try_recv().unwrap().as_deref(), expected);
        }
        state.ask_terminal_folder(4, Some(7));
        let (serial, _) = asked_on(&mut wire);
        let Ok(Out::Files(Ask::Terminal { folder, .. })) = wire.try_recv() else { panic!() };
        // The old reply is in the core's queue when a new dial takes over.
        told(&link, serial, reply(7));
        drop(folder);
        let (_, mut next) = crate::link::test_dial(&link);
        link.opened(None);
        state.pool.run_until_stalled();
        assert!(next.try_recv().is_err());
    }

    /// Every ask of the files page is answered: by the host, or with its
    /// connection's end.
    #[test]
    fn what_the_files_page_asks_is_lost_with_its_connection() {
        use crate::ssh::Out;
        let mut state = state();
        let (notices, seen) = std::sync::mpsc::channel();
        state.notify = Arc::new(QuietNotify { changes: Arc::default(), publications: Some(notices) });
        let told = || seen.try_iter().filter(|(key, _)| key == "files").map(|(_, value)| value).collect::<Vec<_>>();
        let lost = |request: u32| format!(r#"{{"request":{request},"error":"lost"}}"#);
        // With no connection there is nobody to ask.
        state.handle(Cmd::FilesOpen(1));
        assert_eq!(told(), [lost(1)]);

        let mut wire = chat_link(&mut state);
        state.handle(Cmd::FilesOpen(2));
        assert!(matches!(wire.try_recv(), Ok(Out::Files(Ask::List { request: 2, folders })) if folders == ["~"]));
        state.handle(Cmd::FilesList { request: 3, path: "/src".into() });
        assert!(matches!(wire.try_recv(), Ok(Out::Files(Ask::List { request: 3, folders })) if folders == ["/src"]));
        state.handle(Cmd::Files(Ask::Cancel(3)));
        assert!(matches!(wire.try_recv(), Ok(Out::Files(Ask::Cancel(3)))));
        assert!(told().is_empty());
        let dial = state.link.as_ref().unwrap().ask_files(Ask::Cancel(0)).unwrap();
        state.connection_gone("gone", Some(dial + 1));
        assert!(told().is_empty(), "another dial's end is not this one's");
        state.connection_gone("gone", Some(dial));
        assert_eq!(told(), [lost(2)]);
        // A word that comes after all is no news.
        state.on_net(state.link_serial, dial, Net::Files(Said::lost(2)));
        assert!(told().is_empty());
    }

    #[test]
    fn files_make_room_by_closing_only_the_oldest_idle_chat_channels() {
        use crate::ssh::Out;
        let mut state = state();
        let mut wire = chat_link(&mut state);
        for pane in 1..=5 {
            state.chat_cmd(ChatCmd::Open { pane, agent: "pi".into(), subscription: None });
            state.chat.as_mut().unwrap().model.apply(thinkterm_agent_chat::Ev::Hello {
                agent: "pi".into(), protocol: 3, title: None, guessed: false,
            });
        }
        while wire.try_recv().is_ok() {}
        assert_eq!(state.chats_kept.iter().filter(|kept| kept.channel.is_some()).count(), 4);
        for n in 1..=2 {
            state.handle(Cmd::FilesOpen(n));
            assert!(matches!(wire.try_recv(), Ok(Out::ChatClose(generation)) if generation == u64::from(n)));
            assert!(matches!(wire.try_recv(), Ok(Out::Files(Ask::List { request, .. })) if request == n));
        }
        assert_eq!(state.chats_kept.len(), 4);
        assert_eq!(state.chat.as_ref().unwrap().pane, 5);
        assert!(wire.try_recv().is_err());
    }

    fn folder_host(state: &mut State) {
        let params = quic_params();
        state.last_host = Some((params.host.clone(), params.port, params.user.clone()));
        state.ssh = Some(params);
    }

    /// A folder is one of the host's it was chosen on, and of no other's.
    #[test]
    fn an_upload_into_a_folder_goes_to_the_host_it_was_chosen_on() {
        use crate::ssh::Out;
        let mut state = state();
        let mut wire = chat_link(&mut state);
        folder_host(&mut state);
        let connection = state.upload_connection().unwrap();
        let upload = |id| Cmd::UploadTo {
            id, name: "a".into(), path: "/phone/a".into(), folder: "/src".into(), connection: connection.clone(),
        };
        state.handle(Cmd::UploadFor(1));
        state.handle(upload(1));
        assert!(matches!(wire.try_recv(), Ok(Out::UploadTo { id: 1, folder, .. }) if folder == "/src"));
        state.published.lock().unwrap().uploads.insert(2, Default::default());
        state.handle(Cmd::UploadFor(2));
        state.last_host.as_mut().unwrap().0 = "other.example".into();
        state.handle(upload(2));
        assert!(wire.try_recv().is_err());
        let upload = upload_now(&state, 2);
        assert!(upload.done && !upload.error.is_empty());
    }

    #[test]
    fn a_folder_upload_requires_the_same_verified_login_even_on_a_live_link() {
        for change in ["unverified", "changed", "forgotten"] {
            let mut state = state();
            let mut wire = chat_link(&mut state);
            folder_host(&mut state);
            if change == "unverified" {
                state.ssh.as_mut().unwrap().known_host = None;
            }
            state.published.lock().unwrap().uploads.insert(1, Default::default());
            state.handle(Cmd::UploadFor(1));
            match change {
                "changed" => state.ssh.as_mut().unwrap().known_host = Some("new".into()),
                "forgotten" => {
                    state.handle(Cmd::ForgetHostKey);
                    state.ssh = Some(quic_params());
                }
                _ => {}
            }
            let connection = state.upload_connection().unwrap();
            state.handle(Cmd::UploadTo { id: 1, name: "a".into(), path: "/phone/a".into(), folder: "/src".into(), connection });
            let upload = upload_now(&state, 1);
            assert!(upload.done && !upload.error.is_empty(), "{change}");
            assert!(wire.try_recv().is_err(), "{change}");
        }
    }

    #[test]
    fn forgetting_either_key_invalidates_a_folder_upload_before_it_starts() {
        use crate::ssh::Out;
        for forget in [Cmd::ForgetHostKey, Cmd::ForgetJumpHostKey] {
            let mut state = state();
            let mut wire = chat_link(&mut state);
            folder_host(&mut state);
            state.handle(Cmd::FilesList { request: 7, path: "/old".into() });
            assert!(matches!(wire.try_recv(), Ok(Out::Files(Ask::List { request: 7, .. }))));
            let connection = state.upload_connection().unwrap();
            state.published.lock().unwrap().uploads.insert(1, Default::default());
            state.handle(Cmd::UploadFor(1));
            state.handle(forget);
            assert!(!state.files.takes(&Said::lost(7)));
            state.handle(Cmd::UploadTo { id: 1, name: "a".into(), path: "/phone/a".into(), folder: "/old".into(), connection });
            let upload = upload_now(&state, 1);
            assert!(upload.done && !upload.error.is_empty());
            assert!(wire.try_recv().is_err());
            assert!(state.upload_connection().is_some());
        }
    }

    #[test]
    fn a_folder_chosen_before_the_picker_cannot_follow_a_redial() {
        let mut state = state();
        let _wire = chat_link(&mut state);
        folder_host(&mut state);
        let folder = "/chosen".to_string();
        let picked_on = state.upload_connection().unwrap();
        let link = state.link.clone().unwrap();
        let (_, mut newer) = crate::link::test_dial(&link);
        link.opened(None);
        let current = state.upload_connection().unwrap();
        assert_ne!(picked_on, current);
        // The picker returns only now. Both preparation and upload start
        // on the new connection, but the folder came from the old one.
        state.published.lock().unwrap().uploads.insert(1, Default::default());
        state.handle(Cmd::UploadFor(1));
        let upload = |id, connection| Cmd::UploadTo {
            id, name: "a".into(), path: "/phone/a".into(), folder: folder.clone(), connection,
        };
        state.handle(upload(1, picked_on));
        assert!(newer.try_recv().is_err());
        let status = upload_now(&state, 1);
        assert!(status.done);
        assert_eq!(status.error, "connection_changed");
        // Selecting the very same path on the new connection works.
        state.handle(Cmd::UploadFor(2));
        state.handle(upload(2, current));
        assert!(matches!(newer.try_recv(), Ok(crate::ssh::Out::UploadTo { id: 2, .. })));
    }

    #[test]
    fn folder_uploads_require_the_same_open_connection_through_preparation() {
        let mut state = state();
        let mut wire = chat_link(&mut state);
        folder_host(&mut state);
        let connection = state.upload_connection().unwrap();
        let send = |state: &mut State, id| {
            state.published.lock().unwrap().uploads.insert(id, Default::default());
            state.handle(Cmd::UploadTo {
                id, name: "a".into(), path: "/phone/a".into(), folder: "/src".into(),
                connection: connection.clone(),
            });
            let upload = upload_now(state, id);
            assert!(upload.done && !upload.error.is_empty());
        };
        send(&mut state, 1); // No uploadBegin.
        state.handle(Cmd::UploadFor(2));
        state.link_serial += 1; // New link at the same address.
        send(&mut state, 2);
        assert!(wire.try_recv().is_err());

        state.handle(Cmd::UploadFor(3));
        let link = state.link.clone().unwrap();
        let (_, mut newer) = crate::link::test_dial(&link);
        state.handle(Cmd::UploadFor(4)); // No open connection yet.
        link.opened(None);
        send(&mut state, 3);
        send(&mut state, 4);
        state.last_host = None;
        state.handle(Cmd::UploadFor(5));
        send(&mut state, 5);
        assert!(newer.try_recv().is_err());
    }

    #[test]
    fn a_delayed_file_never_crosses_an_identity_change() {
        for draft in [false, true] {
            for change in ["pin", "disconnect", "forgotten", "jump", "cancelled"] {
                let mut state = state();
                state.ssh = Some(quic_params());
                let id = 42;
                state.handle(Cmd::UploadFor(id));
                match change {
                    "pin" => state.ssh.as_mut().unwrap().known_host = Some("new".into()),
                    "disconnect" => {
                        state.handle(Cmd::Disconnect);
                        state.ssh = Some(quic_params());
                    }
                    "forgotten" => {
                        state.handle(Cmd::ForgetHostKey);
                        state.ssh = Some(quic_params());
                    }
                    "jump" => state.handle(Cmd::ForgetJumpHostKey),
                    _ => state.handle(Cmd::CancelUpload(id)),
                }
                let mut wire = chat_link(&mut state);
                state.published.lock().unwrap().uploads.insert(id, Default::default());
                state.handle(Cmd::Upload { id, name: "notes".into(), path: "/phone".into(), draft });
                assert!(wire.try_recv().is_err(), "{change}");
                assert!(upload_now(&state, id).done);
                assert!(state.upload_hosts.is_empty() && state.upload_dials.is_empty());
            }
        }
    }

    #[test]
    fn losing_the_upload_reply_warns_once_without_guessing_a_path() {
        use crate::ssh::Out;
        for (sent, total, draft, warn) in [(9, 10, true, false), (10, 10, true, true),
                                           (0, 0, true, true), (10, 10, false, false)] {
            let mut state = state();
            let mut wire = chat_link(&mut state);
            let (notices, seen) = std::sync::mpsc::channel();
            state.notify = Arc::new(QuietNotify { changes: Arc::default(), publications: Some(notices) });
            state.ssh = Some(quic_params());
            let id = 42;
            state.handle(Cmd::UploadFor(id));
            state.handle(Cmd::Upload { id, name: "photo".into(), path: "/phone".into(), draft });
            assert!(matches!(wire.try_recv(), Ok(Out::Upload { .. })));
            let dial = state.upload_dials[&id];
            state.on_net(state.link_serial, dial, Net::UploadProgress { id, sent, total });
            state.end_uploads_on(dial, "connection lost");
            state.handle(Cmd::FinishChatUpload { id, discard: true });
            assert_eq!(seen.try_iter().filter(|(key, _)| key == "draft_cleanup_failed").count(), usize::from(warn));
            assert!(wire.try_recv().is_err());
            assert!(state.draft_uploads.is_empty());
        }
    }

    #[test]
    fn a_draft_can_only_be_discarded_on_its_pinned_account() {
        use crate::ssh::{DraftFile, Out};
        let mut state = state();
        let mut wire = chat_link(&mut state);
        let (notices, seen) = std::sync::mpsc::channel();
        state.notify = Arc::new(QuietNotify { changes: Arc::default(), publications: Some(notices) });
        let begin = |state: &mut State, id| {
            state.ssh = Some(quic_params());
            state.handle(Cmd::UploadFor(id));
            state.handle(Cmd::Upload { id, name: "photo".into(), path: "/phone".into(), draft: true });
        };
        let landed = |state: &mut State, id| {
            let path = "/home/me/ThinkTerm_Uploads/photo";
            let hash = ring::digest::Context::new(&ring::digest::SHA256);
            let net = Net::Uploaded {
                id, result: Ok(path.into()), draft: Some(DraftFile::new(path, hash, false)),
            };
            state.on_net(state.link_serial, state.upload_dials[&id], net);
        };
        let discard = |id| Cmd::FinishChatUpload { id, discard: true };
        for id in 1..=6 {
            begin(&mut state, id);
            assert!(matches!(wire.try_recv(), Ok(Out::Upload { draft: true, .. })));
            landed(&mut state, id);
            let params = state.ssh.as_mut().unwrap();
            match id {
                1 => params.user = "different account".into(),
                2 => params.host = "different.example".into(),
                3 => params.port += 1,
                4 => params.known_host = Some("changed".into()),
                5 => params.known_host = None,
                // Sent or uncertain: the receipt is relinquished for good.
                _ => state.handle(Cmd::FinishChatUpload { id, discard: false }),
            }
            state.handle(discard(id));
            assert!(wire.try_recv().is_err());
            assert!(state.draft_uploads.is_empty());
        }
        assert_eq!(seen.try_iter().filter(|(key, _)| key == "draft_cleanup_failed").count(), 5);

        // Removal before the upload reply, and after it, both clean up once.
        for id in [7, 8] {
            begin(&mut state, id);
            assert!(matches!(wire.try_recv(), Ok(Out::Upload { draft: true, .. })));
            let dial = state.upload_dials[&id];
            if id == 7 {
                state.handle(discard(id));
                assert!(matches!(wire.try_recv(), Ok(Out::CancelUpload(7))));
            }
            landed(&mut state, id);
            state.handle(discard(id));
            assert!(matches!(wire.try_recv(), Ok(Out::DiscardDraft { id: got, .. }) if got == id));
            assert!(wire.try_recv().is_err());
            state.on_net(state.link_serial, dial, Net::DraftDiscarded { id, removed: id == 7 });
            assert!(state.draft_uploads.is_empty());
        }
        assert_eq!(seen.try_iter().filter(|(key, _)| key == "draft_cleanup_failed").count(), 1);
    }

    /// A file still on its way when its chat closes or the host changes:
    /// the app gives it up (cancel, then finish without discarding), and the
    /// core still sees it to its end. What lands is taken away again; a
    /// cleanup that cannot be checked is warned of; a clean cancel is not.
    #[test]
    fn abandoning_a_draft_cleans_up_even_if_the_receipt_won_the_race() {
        use crate::ssh::{DraftFile, Out};
        for reply_at in 0..=2 {
            let mut state = state();
            let mut wire = chat_link(&mut state);
            let (notices, seen) = std::sync::mpsc::channel();
            state.notify = Arc::new(QuietNotify { changes: Arc::default(), publications: Some(notices) });
            state.ssh = Some(quic_params());
            let id = 1;
            state.handle(Cmd::UploadFor(id));
            state.handle(Cmd::Upload { id, name: "a".into(), path: "/phone".into(), draft: true });
            assert!(matches!(wire.try_recv(), Ok(Out::Upload { .. })));
            let dial = state.upload_dials[&id];
            let path = "/home/me/ThinkTerm_Uploads/a";
            // Both clients cancel then release when the chip still shows progress.
            for step in 0..=2 {
                if step == reply_at {
                    let hash = ring::digest::Context::new(&ring::digest::SHA256);
                    state.on_net(state.link_serial, dial, Net::Uploaded {
                        id, result: Ok(path.into()), draft: Some(DraftFile::new(path, hash, false)),
                    });
                }
                match step {
                    0 => state.handle(Cmd::CancelUpload(id)),
                    1 => state.handle(Cmd::FinishChatUpload { id, discard: false }),
                    _ => {}
                }
            }
            if reply_at != 0 {
                assert!(matches!(wire.try_recv(), Ok(Out::CancelUpload(1))));
            }
            assert!(matches!(wire.try_recv(), Ok(Out::DiscardDraft { id: 1, .. })));
            assert!(wire.try_recv().is_err());
            state.on_net(state.link_serial, dial, Net::DraftDiscarded { id, removed: false });
            assert!(state.draft_uploads.is_empty());
            assert_eq!(seen.try_iter().filter(|(key, _)| key == "draft_cleanup_failed").count(), 1);
        }
    }

    #[test]
    fn an_upload_given_up_on_its_way_is_still_cleaned_up_or_warned_of() {
        use crate::ssh::{DraftFile, Out};
        let path = "/home/me/ThinkTerm_Uploads/photo";
        let receipt = || Some(DraftFile::new(path, ring::digest::Context::new(&ring::digest::SHA256), false));
        for (end, removes, warns) in [
            (Net::Uploaded { id: 1, result: Err("draft cleanup unconfirmed".into()), draft: None }, false, true),
            (Net::Uploaded { id: 1, result: Err("draft cleanup failed".into()), draft: None }, false, true),
            (Net::Uploaded { id: 1, result: Err("cancelled".into()), draft: None }, false, false),
            (Net::Uploaded { id: 1, result: Ok(path.into()), draft: receipt() }, true, false),
        ] {
            let mut state = state();
            let mut wire = chat_link(&mut state);
            let (notices, seen) = std::sync::mpsc::channel();
            state.notify = Arc::new(QuietNotify { changes: Arc::default(), publications: Some(notices) });
            state.ssh = Some(quic_params());
            let id = 1;
            state.handle(Cmd::UploadFor(id));
            state.handle(Cmd::Upload { id, name: "photo".into(), path: "/phone".into(), draft: true });
            assert!(matches!(wire.try_recv(), Ok(Out::Upload { draft: true, .. })));
            let dial = state.upload_dials[&id];
            state.on_net(state.link_serial, dial, Net::UploadProgress { id, sent: 10, total: 10 });
            state.handle(Cmd::CancelUpload(id));
            state.handle(Cmd::FinishChatUpload { id, discard: false });
            while let Ok(out) = wire.try_recv() {
                assert!(matches!(out, Out::CancelUpload(1)));
            }
            state.on_net(state.link_serial, dial, end);
            if removes {
                assert!(matches!(wire.try_recv(), Ok(Out::DiscardDraft { id: 1, .. })));
                state.on_net(state.link_serial, dial, Net::DraftDiscarded { id, removed: true });
            }
            assert!(wire.try_recv().is_err());
            assert!(state.draft_uploads.is_empty());
            let warned = seen.try_iter().filter(|(key, _)| key == "draft_cleanup_failed").count();
            assert_eq!(warned, usize::from(warns));
        }
    }

    #[test]
    fn a_dial_given_up_closing_late_ends_its_uploads_not_the_next_ones() {
        let mut state = state();
        let serial = state.link_serial;
        let link = crate::link::test_link();
        state.link = Some(link.clone());
        let up = || Net::Connected {
            via: None,
            quic: None,
            windows: false,
        };
        // The first dial, up, carrying an upload; then given up on.
        let (first, mut first_wire) = crate::link::test_dial(&link);
        state.handle(Cmd::Net { serial, dial: first, net: up() });
        upload_on(&mut state, &mut first_wire, 1);
        link.shutdown();
        // The next, up, carrying one of its own -- before the first's
        // connection has said it ended.
        let (second, mut second_wire) = crate::link::test_dial(&link);
        state.handle(Cmd::Net { serial, dial: second, net: up() });
        upload_on(&mut state, &mut second_wire, 2);
        state.handle(Cmd::Net { serial, dial: second, net: Net::UploadProgress { id: 2, sent: 4, total: 10 } });
        state.handle(Cmd::Net { serial, dial: first, net: Net::Closed("closed by the client".into()) });
        let gone = upload_now(&state, 1);
        assert!(gone.done && gone.error == "closed by the client", "the first's ended with it");
        let going = upload_now(&state, 2);
        assert!(!going.done && going.error.is_empty(), "the next's goes on");
        assert_eq!((going.sent, going.total), (4, 10));
        state.handle(Cmd::Net { serial, dial: second, net: Net::UploadProgress { id: 2, sent: 10, total: 10 } });
        let path = "~/ThinkTerm_Uploads/notes.txt";
        state.handle(Cmd::Net { serial, dial: second, net: Net::Uploaded { draft: None, id: 2, result: Ok(path.into()) } });
        let done = upload_now(&state, 2);
        assert!(done.done && done.error.is_empty() && done.path == path);
        assert_eq!(done.sent, 10);
    }

    /// The reverse: the next dial ends first, never up, while the one
    /// given up on still carries its upload. That end is not the upload's:
    /// it goes as its own dial says, here got there before that dial went.
    #[test]
    fn the_next_dial_ending_first_leaves_the_last_ones_uploads() {
        let mut state = state();
        let serial = state.link_serial;
        let link = crate::link::test_link();
        state.link = Some(link.clone());
        let (first, mut first_wire) = crate::link::test_dial(&link);
        let up = Net::Connected {
            via: None,
            quic: None,
            windows: false,
        };
        state.handle(Cmd::Net {
            serial,
            dial: first,
            net: up,
        });
        upload_on(&mut state, &mut first_wire, 1);
        link.shutdown();
        let (second, _) = crate::link::test_dial(&link);
        state.handle(Cmd::Net {
            serial,
            dial: second,
            net: Net::Closed("refused".into()),
        });
        let going = upload_now(&state, 1);
        assert!(
            !going.done && going.error.is_empty(),
            "the next's end is not its"
        );
        let path = "~/ThinkTerm_Uploads/notes.txt";
        let got_there = Net::Uploaded {
            draft: None,
            id: 1,
            result: Ok(path.into()),
        };
        state.handle(Cmd::Net {
            serial,
            dial: first,
            net: got_there,
        });
        state.handle(Cmd::Net {
            serial,
            dial: first,
            net: Net::Closed("closed by the client".into()),
        });
        let done = upload_now(&state, 1);
        assert!(done.done && done.error.is_empty() && done.path == path);
    }

    #[test]
    fn a_dial_given_up_cannot_fail_the_one_after_it() {
        let mut state = state();
        let serial = state.link_serial;
        let link = crate::link::test_link();
        let (first, _) = link.begin_dial();
        link.opened(None);
        state.link = Some(link.clone());
        // The App lets the reconnect go, then dials again on the same link
        // before the first dial's thread has said goodbye.
        link.shutdown();
        let (second, mut answer) = link.begin_dial();
        state.handle(Cmd::Net {
            serial,
            dial: first,
            net: Net::Connected {
                via: None,
                quic: None,
                windows: false,
            },
        });
        state.handle(Cmd::Net {
            serial,
            dial: first,
            net: Net::Closed("let go".into()),
        });
        assert!(
            matches!(answer.try_recv(), Ok(None)),
            "the second dial still waits for its own"
        );
        assert!(!link.is_open());
        // Its own close still ends it.
        state.handle(Cmd::Net { serial, dial: second, net: Net::Closed("refused".into()) });
        assert!(matches!(answer.try_recv(), Ok(Some(Err(_)))));
    }

    /// Seconds after `t0`.
    fn at(t0: Instant, secs: f64) -> Instant {
        t0 + Duration::from_secs_f64(secs)
    }

    #[test]
    fn an_agent_that_worked_and_stayed_stopped_is_finished_once() {
        let t0 = Instant::now();
        let mut runs = AgentRuns::default();
        runs.note(&[(1, "working")], t0);
        runs.note(&[(1, "done")], at(t0, 10.0));
        assert_eq!(runs.next_due(), Some(at(t0, 10.0) + AGENT_STOP_SETTLE));
        assert!(runs.finished(at(t0, 10.5)).is_empty(), "not settled yet");
        assert_eq!(runs.finished(at(t0, 11.0)), vec![1]);
        assert!(runs.finished(at(t0, 20.0)).is_empty(), "told once");
        assert_eq!(runs.next_due(), None);
    }

    #[test]
    fn a_short_pause_is_the_same_run_and_its_start_counts() {
        let t0 = Instant::now();
        let mut runs = AgentRuns::default();
        runs.note(&[(1, "working")], t0);
        runs.note(&[(1, "idle")], at(t0, 3.0));
        runs.note(&[(1, "working")], at(t0, 3.3));
        assert!(runs.finished(at(t0, 4.0)).is_empty(), "back at work: no end");
        // Three seconds, then three more: one run of six, which is news.
        runs.note(&[(1, "idle")], at(t0, 6.0));
        assert_eq!(runs.finished(at(t0, 7.0)), vec![1]);
    }

    #[test]
    fn short_work_waiting_and_going_away_are_no_finish() {
        let t0 = Instant::now();
        let mut runs = AgentRuns::default();
        runs.note(&[(1, "working"), (2, "working"), (3, "working"), (4, "working")], t0);
        // 1 answered at once; 2 asks the person; 3's pane closed; 4 failed.
        runs.note(&[(1, "idle"), (2, "blocked")], at(t0, 2.0));
        assert!(runs.finished(at(t0, 5.0)).is_empty());
        runs.note(&[(1, "working"), (2, "blocked"), (4, "working")], at(t0, 6.0));
        runs.note(&[(1, "working"), (2, "blocked"), (4, "error")], at(t0, 20.0));
        assert_eq!(runs.finished(at(t0, 21.0)), vec![4], "a failure ends a run too");
    }

    #[test]
    fn a_stopped_agent_gone_before_it_settled_is_not_told() {
        let t0 = Instant::now();
        let mut runs = AgentRuns::default();
        runs.note(&[(1, "working")], t0);
        runs.note(&[(1, "idle")], at(t0, 10.0));
        runs.note(&[], at(t0, 10.2));
        assert!(runs.finished(at(t0, 11.0)).is_empty());
        runs.note(&[(1, "working")], at(t0, 12.0));
        runs.clear();
        runs.note(&[(1, "idle")], at(t0, 30.0));
        assert!(runs.finished(at(t0, 31.0)).is_empty(), "another server's pane 1");
    }

    #[test]
    fn a_run_that_waited_on_the_person_keeps_its_start() {
        let t0 = Instant::now();
        let mut runs = AgentRuns::default();
        // Twenty seconds of work, a question, three seconds more: one run.
        runs.note(&[(1, "working"), (2, "working")], t0);
        runs.note(&[(1, "blocked"), (2, "blocked")], at(t0, 20.0));
        runs.note(&[(1, "working"), (2, "idle")], at(t0, 60.0));
        runs.note(&[(1, "idle"), (2, "idle")], at(t0, 63.0));
        assert_eq!(runs.finished(at(t0, 64.0)), vec![1], "a wait that ends in rest is no finish");
        runs.note(&[(1, "working")], at(t0, 70.0));
        runs.note(&[(1, "blocked")], at(t0, 71.0));
        runs.note(&[], at(t0, 72.0));
        runs.note(&[(1, "working")], at(t0, 73.0));
        runs.note(&[(1, "idle")], at(t0, 75.0));
        assert!(runs.finished(at(t0, 76.0)).is_empty(), "its pane gone meanwhile: a new run");
    }

    #[test]
    fn a_run_whose_end_nobody_saw_is_no_finish() {
        let t0 = Instant::now();
        let mut runs = AgentRuns::default();
        runs.note(&[(1, "working"), (2, "working")], t0);
        runs.note(&[(1, "idle"), (2, "working")], at(t0, 10.0));
        // The connection goes; when it is back, 2 is found at rest.
        runs.lost_sight();
        runs.note(&[(1, "idle"), (2, "idle")], at(t0, 130.0));
        assert_eq!(runs.finished(at(t0, 131.0)), vec![1], "1 was seen to stop: told");
        runs.note(&[(2, "working")], at(t0, 140.0));
        runs.note(&[(2, "idle")], at(t0, 146.0));
        assert_eq!(runs.finished(at(t0, 147.0)), vec![2], "a run seen whole after it is");
    }

    #[test]
    fn a_run_due_while_the_agents_cannot_be_looked_at_wakes_nothing() {
        let mut state = state();
        let now = Instant::now();
        let before = state.wait(now);
        let t0 = now.checked_sub(Duration::from_secs(30)).unwrap();
        state.agent_runs.note(&[(1, "working")], t0);
        state.agent_runs.note(&[(1, "idle")], at(t0, 10.0));
        assert!(state.agent_runs.next_due().is_some_and(|due| due < now));
        assert_eq!(state.wait(now), before, "no App: the loop does not spin on it");
    }

    #[test]
    fn agents_waiting_when_the_connection_is_let_go_are_told_again_as_such() {
        let mut state = state();
        state.agents_waiting.insert(3, "Permission · Bash".into());
        state.handle(Cmd::Disconnect);
        assert!(state.agents_waiting.is_empty());
        let told = |panes: &[u32]| panes.iter().map(|&p| (p, "Permission · Bash".to_string())).collect();
        assert_eq!(state.agents_waited, told(&[3]));
        // Let go again before the next connection told them: still told.
        state.agents_waiting.insert(4, "Permission · Bash".into());
        state.handle(Cmd::Disconnect);
        assert_eq!(state.agents_waited, told(&[3, 4]));
        state.forget_agents();
        assert!(state.agents_waited.is_empty(), "another server's are no such");
    }

    #[test]
    fn a_programs_notification_said_over_and_over_is_told_once_until_it_is_quiet() {
        let mut said = std::collections::HashMap::new();
        let start = Instant::now();
        let at = |secs: u64| start + Duration::from_secs(secs);
        assert!(!notice_repeats(&mut said, 1, "\nstill building".into(), at(0)));
        assert!(notice_repeats(&mut said, 1, "\nstill building".into(), at(2)));
        // Said every few seconds, it stays quiet however long it goes on.
        assert!(notice_repeats(&mut said, 1, "\nstill building".into(), at(50)));
        assert!(notice_repeats(&mut said, 1, "\nstill building".into(), at(100)));
        // Other words, or another pane's, are told; so are the same words
        // after a quiet minute.
        assert!(!notice_repeats(&mut said, 2, "\nstill building".into(), at(100)));
        assert!(!notice_repeats(&mut said, 1, "Build\ndone".into(), at(101)));
        assert!(!notice_repeats(&mut said, 1, "Build\ndone".into(), at(101 + NOTICE_REPEAT_QUIET.as_secs())));
    }

    #[test]
    fn an_install_closed_past_stopping_goes_on_out_of_sight_and_shows_again() {
        use crate::install::{Done, Event, Reply, Sheet, Step};
        let mut state = state();
        let (published, publications) = std::sync::mpsc::channel();
        state.notify = Arc::new(QuietNotify { changes: Arc::default(), publications: Some(published) });
        let said = |publications: &std::sync::mpsc::Receiver<(String, String)>| {
            let mut last = None;
            while let Ok((key, value)) = publications.try_recv() {
                if key == "host_install" {
                    last = Some(value);
                }
            }
            last
        };
        let (replies, mut asked) = tokio::sync::mpsc::unbounded_channel();
        let mut sheet = Sheet::new(7, true, "9.9.9".into());
        sheet.event(Event::Step(Step::Installing));
        state.install = Some(Installing { sheet, replies: Some(replies), closed: false });

        // Closed while the host is being changed: hidden, not stopped.
        state.install_close();
        state.report_install();
        assert_eq!(said(&publications).as_deref(), Some(""));
        assert!(asked.try_recv().is_err(), "no answer sent to a question not asked");
        // Its question then has no one to answer it: no.
        state.install_event(7, Event::AskRestart);
        assert_eq!(asked.try_recv().ok(), Some(Reply::No));
        state.report_install();
        assert_eq!(said(&publications).as_deref(), Some(""));
        // Opened again: shown, as it is, and kept to its end.
        state.install_start(true, "9.9.9".into());
        state.report_install();
        let shown: serde_json::Value = serde_json::from_str(&said(&publications).unwrap()).unwrap();
        assert_eq!(shown["id"], 7);
        assert_eq!(shown["phase"], "asking_restart");
        state.install_event(7, Event::Done(Done::LeftRunning));
        state.report_install();
        let shown: serde_json::Value = serde_json::from_str(&said(&publications).unwrap()).unwrap();
        assert_eq!(shown["done"], "left_running");

        // Closed while it may still stop: told to, out of sight, and gone
        // once it has. Until then an install asked for is this one, not a
        // second beside it (the job may have gone past stopping unheard).
        let (replies, mut asked) = tokio::sync::mpsc::unbounded_channel();
        let mut sheet = Sheet::new(8, false, "9.9.9".into());
        sheet.event(Event::Step(Step::LookingUp));
        state.install = Some(Installing { sheet, replies: Some(replies), closed: false });
        state.install_close();
        assert_eq!(asked.try_recv().ok(), Some(Reply::No));
        state.report_install();
        assert_eq!(said(&publications).as_deref(), Some(""));
        state.install_start(false, "9.9.9".into());
        assert_eq!(state.install.as_ref().map(|install| (install.sheet.id, install.closed)), Some((8, false)));
        state.install_close();
        state.install_event(8, Event::Done(Done::Declined));
        assert!(state.install.is_none());
        state.report_install();
        assert_eq!(said(&publications).as_deref(), Some(""));
    }
}
