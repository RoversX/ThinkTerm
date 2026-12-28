//! Codex: its app-server daemon, which the TUI in the pane is itself a
//! client of. The bridge is one more client of the same daemon. It finds
//! the pane's thread among those loaded, joins it, and from then on sees
//! what the TUI sees and may do what the TUI may: say something (a turn
//! of its own, or added to the running one), stop the turn, answer an
//! approval -- the first answer from any client wins, and the daemon tells
//! the others it was given.
//!
//! The daemon listens on a Unix socket under `CODEX_HOME` and speaks
//! JSON-RPC (without the `jsonrpc` member) in WebSocket text messages.

use super::files::{said_of_write, same_dir};
use super::rollout::Rollout;
use super::{head, home, now, read_ops, tail, ws, Input, Out, Target, Watched};
use crate::{
    paths, AgentState, Ask, AskKind, Attachment, Choice, CommandInfo, CommandKind, Ev, FileEdit,
    Item, Look, LookKind, ModelChoice, Need, NoteKind, Op, Question, QuestionOption, Status,
};
use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a call made while setting up may wait for its answer.
const CALL_WAIT: Duration = Duration::from_secs(30);
/// Turns of history sent at a time.
const TURNS_AT_ONCE: u32 = 6;
/// What is kept of a command's output and a file's diff.
const OUTPUT_KEPT: usize = 6 << 10;
const DIFF_KEPT: usize = 24 << 10;
/// Files of one change whose diff is kept.
const DIFFS_KEPT: usize = 12;
/// What is kept of what the agent said or thought, each, and of a command.
const TEXT_KEPT: usize = 256 << 10;
/// What is shown of a command asked about: its start, said to go on.
const ASK_KEPT: usize = 16 << 10;
/// The loaded threads looked at, at most: each costs a call.
const THREADS_LOOKED_AT: usize = 64;
/// The MCP server Codex's terminal UI gives each thread it starts or
/// resumes: its own, on a port the UI listens on. Which UI a thread is
/// with, then, however many share its folder.
const UI_SERVER: &str = "codex_tui";
/// How long to wait for each batch of thread metadata or UI origins.
const OWNERS_WAIT: Duration = Duration::from_secs(5);
/// The terminal can exit without the shared daemon closing our thread.
const UI_CHECK: Duration = Duration::from_secs(1);
/// What is shown of a skill's description.
const DESCRIPTION_KEPT: usize = 300;
/// How often what the agent is writing is sent as it grows.
const WRITING_EVERY: Duration = Duration::from_millis(150);
/// Codex's own commands the chat runs, as Codex words them: name, what it
/// does, what follows it.
const OWN_COMMANDS: [(&str, &str, Option<&str>); 3] = [
    ("/compact", "Summarize the conversation to free up context", None),
    ("/review", "Review the current changes and find issues", Some("[instructions]")),
    ("/rename", "Rename the conversation", Some("<name>")),
];
/// Codex's own commands that need its terminal: said so, rather than sent
/// to the model as words.
const TERMINAL_COMMANDS: [&str; 22] = [
    "new", "resume", "fork", "init", "diff", "mention", "status", "mcp", "apps", "skills", "approvals",
    "permissions", "personality", "plan", "collab", "agent", "logout", "quit", "exit", "feedback", "undo", "statusline",
];

/// What Codex runs as.
pub(super) const PROGRAMS: &[&str] = &["codex"];

/// Codex's folder: as the Codex in the pane has it, where that can be
/// read, else as this process's environment says.
pub fn codex_home(target: &Target) -> PathBuf {
    let set = super::pane_env(target, PROGRAMS, "CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("CODEX_HOME").map(PathBuf::from));
    match set.filter(|dir| !dir.as_os_str().is_empty()) {
        Some(dir) => dir,
        None => home().join(".codex"),
    }
}

/// Where the managed daemon listens.
pub fn socket_path(target: &Target) -> PathBuf {
    codex_home(target).join("app-server-control").join("app-server-control.sock")
}

/// The daemon, as the bridge's loop talks to it.
struct Daemon {
    writer: Arc<Mutex<ws::Writer>>,
    rx: mpsc::Receiver<Input<Value>>,
    /// What came while a call waited for its answer, in order.
    later: VecDeque<Input<Value>>,
    next_id: u64,
}

impl Daemon {
    fn send(&self, message: &Value) -> Result<()> {
        let mut writer = self.writer.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        writer.text(&message.to_string()).context("writing to the Codex daemon")
    }

    /// Sends a request and goes on; its answer comes back through `next`.
    fn request(&mut self, method: &str, params: Value) -> Result<u64> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(&json!({ "id": id, "method": method, "params": params }))?;
        Ok(id)
    }

    /// Sends a request and waits for its answer: the result, or the
    /// daemon's error as the error.
    fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.request(method, params)?;
        let deadline = Instant::now() + CALL_WAIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let input = self
                .rx
                .recv_timeout(left)
                .map_err(|_| anyhow!("no answer from the Codex daemon to {method}"))?;
            match input {
                Input::Agent(message) if message.get("id").and_then(Value::as_u64) == Some(id) && message.get("method").is_none() => {
                    if let Some(error) = message.get("error") {
                        let text = error.get("message").and_then(Value::as_str).unwrap_or("error");
                        return Err(anyhow!("{method}: {text}"));
                    }
                    return Ok(message.get("result").cloned().unwrap_or(Value::Null));
                }
                Input::AgentGone(why) => return Err(anyhow!("the Codex daemon went away: {why}")),
                other => self.later.push_back(other),
            }
        }
    }

    /// Sends requests together and waits for their answers until `wait`
    /// passes: each the result, `None` for one refused or not answered in
    /// time (whose answer, coming later, goes unused).
    fn call_all(&mut self, calls: Vec<(&str, Value)>, wait: Duration) -> Result<Vec<Option<Value>>> {
        let mut waiting = HashMap::new();
        for (at, (method, params)) in calls.into_iter().enumerate() {
            waiting.insert(self.request(method, params)?, at);
        }
        let mut answers = vec![None; waiting.len()];
        let deadline = Instant::now() + wait;
        while !waiting.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            let Ok(input) = self.rx.recv_timeout(left) else {
                break;
            };
            match input {
                Input::Agent(message) if message.get("method").is_none() => {
                    match message.get("id").and_then(Value::as_u64).and_then(|id| waiting.remove(&id)) {
                        Some(at) if message.get("error").is_none() => answers[at] = message.get("result").cloned(),
                        Some(_) => {}
                        None => self.later.push_back(Input::Agent(message)),
                    }
                }
                Input::AgentGone(why) => return Err(anyhow!("the Codex daemon went away: {why}")),
                other => self.later.push_back(other),
            }
        }
        Ok(answers)
    }

    /// The next input; `Some(None)` when `wait` (if given) passes first,
    /// `None` once nothing more can come.
    fn next(&mut self, wait: Option<Duration>) -> Option<Option<Input<Value>>> {
        if let Some(input) = self.later.pop_front() {
            return Some(Some(input));
        }
        match wait {
            None => self.rx.recv().ok().map(Some),
            Some(wait) => match self.rx.recv_timeout(wait) {
                Ok(input) => Some(Some(input)),
                Err(mpsc::RecvTimeoutError::Timeout) => Some(None),
                Err(mpsc::RecvTimeoutError::Disconnected) => None,
            },
        }
    }

    fn close(&self) {
        let mut writer = self.writer.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = writer.close();
    }
}

fn connect(target: &Target, input: impl BufRead + Send + 'static, out: &Out, place: super::Place) -> Result<Daemon> {
    let path = socket_path(target);
    let (mut reader, writer) =
        ws::connect(&path).with_context(|| format!("connecting to the Codex daemon at {}", path.display()))?;
    let writer = Arc::new(Mutex::new(writer));
    let (tx, rx) = mpsc::channel();
    {
        let (tx, writer) = (tx.clone(), Arc::clone(&writer));
        std::thread::spawn(move || loop {
            match reader.next() {
                Ok(ws::Message::Text(text)) => match serde_json::from_str::<Value>(&text) {
                    Ok(message) => {
                        if tx.send(Input::Agent(message)).is_err() {
                            return;
                        }
                    }
                    Err(err) => log::warn!("agent chat: not JSON from the Codex daemon: {err}"),
                },
                Ok(ws::Message::Ping(payload)) => {
                    let mut writer = writer.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    let _ = writer.pong(&payload);
                }
                Ok(ws::Message::Close) => {
                    let _ = tx.send(Input::AgentGone("it closed the connection".into()));
                    return;
                }
                Err(err) => {
                    let _ = tx.send(Input::AgentGone(err.to_string()));
                    return;
                }
            }
        });
    }
    read_ops(input, tx, out.clone(), place);
    let mut daemon = Daemon {
        writer,
        rx,
        later: VecDeque::new(),
        next_id: 0,
    };
    daemon.call(
        "initialize",
        json!({
            "clientInfo": { "name": "thinkterm", "title": "ThinkTerm", "version": env!("CARGO_PKG_VERSION") },
            "capabilities": { "experimentalApi": true },
        }),
    )?;
    daemon.send(&json!({ "method": "initialized" }))?;
    Ok(daemon)
}

/// A loaded conversation that may belong to the pane.
#[derive(Debug)]
struct Found {
    id: String,
    /// The terminal client that owns this thread's UI port.
    ui_pid: Option<u32>,
    name: Option<String>,
    status: Value,
    preview: String,
    /// The file Codex keeps of the thread.
    path: Option<PathBuf>,
}

/// Whether a pane's processes can be seen here ([`super::pane_procs`]):
/// elsewhere none is ever seen, and that says nothing of the pane.
const SEES_PANE_PROCESSES: bool = cfg!(any(target_os = "linux", target_os = "macos", windows));

/// The ports the pane's Codex listens on, where that can be read: its
/// terminal UI serves the threads it is with on one of them ([`UI_SERVER`]).
/// None when no Codex is seen in the pane.
fn ui_ports(procs: &[super::PaneProc]) -> Option<Vec<(u16, u32)>> {
    if procs.is_empty() {
        return None;
    }
    let mut ports = Vec::new();
    for proc in procs {
        for port in super::listening_ports(proc.pid) {
            ports.push((port, proc.pid));
        }
    }
    Some(ports)
}

/// Without a UI port, only an unambiguous process in this pane can
/// supply the missing project directory. Resolve it before listing threads.
fn pane_folder(procs: &[super::PaneProc]) -> Option<PathBuf> {
    let [proc] = procs else { return None };
    super::folder_of(proc.pid).filter(|path| path.is_absolute())
}

/// Whose a thread is, as the port its UI's server listens on tells.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Owner {
    /// The pane's Codex.
    Pane(u32),
    /// Another Codex's.
    Other,
    /// Not told: no UI serves it (another kind of client started it, or a
    /// Codex from before such servers), or the daemon did not say.
    Unknown,
}

/// Whose a thread is, from the daemon's `mcpServerStatus/list` of the
/// thread's UI server, against the ports the pane's Codex listens on.
fn owner_of(listed: Option<&Value>, ports: &[(u16, u32)]) -> Owner {
    let origin = listed
        .and_then(|listed| listed["data"].as_array())
        .into_iter()
        .flatten()
        .find(|server| server["name"].as_str() == Some(UI_SERVER))
        .and_then(|server| server["httpOrigin"].as_str());
    match origin.and_then(local_port) {
        Some(port) => ports.iter().find(|(p, _)| *p == port).map_or(Owner::Other, |&(_, pid)| Owner::Pane(pid)),
        None => Owner::Unknown,
    }
}

/// The port of an origin on this machine (`http://127.0.0.1:34991`); none
/// for another machine's, which this one's ports say nothing of.
fn local_port(origin: &str) -> Option<u16> {
    let rest = origin.strip_prefix("http://").or_else(|| origin.strip_prefix("https://"))?;
    let (host, port) = rest.trim_end_matches('/').rsplit_once(':')?;
    let here = host == "localhost" || host == "[::1]" || host.starts_with("127.");
    here.then(|| port.parse().ok()).flatten()
}

/// The mux can see a new Codex before it has registered its UI server.
/// While the pane's Codex listens on no port yet, give that server a
/// chance to appear before offering folder matches. One that listens
/// already, or no Codex in the pane, is not waited for: a thread another
/// kind of client started has no UI server to wait for.
fn current_threads(
    daemon: &mut Daemon,
    cwd: Option<&Path>,
    mut ports: impl FnMut() -> Option<Vec<(u16, u32)>>,
) -> Result<Vec<Found>> {
    let started = Instant::now();
    let mut listening = ports();
    let mut found = find_threads(daemon, cwd, listening.as_deref().unwrap_or_default())?;
    for delay in [100, 250, 500] {
        let starting = listening.as_ref().is_some_and(Vec::is_empty);
        if !starting
            || found.iter().any(|f| f.ui_pid.is_some())
            || started.elapsed() >= Duration::from_secs(1)
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(delay));
        listening = ports();
        if SEES_PANE_PROCESSES && listening.is_none() {
            return Ok(Vec::new());
        }
        found = find_threads(daemon, cwd, listening.as_deref().unwrap_or_default())?;
    }
    Ok(found)
}

fn find_threads(daemon: &mut Daemon, cwd: Option<&Path>, ports: &[(u16, u32)]) -> Result<Vec<Found>> {
    let mut ids = Vec::<String>::new();
    let mut cursor = Value::Null;
    loop {
        let listed = daemon.call("thread/loaded/list", json!({ "cursor": cursor }))?;
        let page = listed["data"].as_array().context("missing loaded Codex threads")?;
        for id in page {
            let id = id.as_str().filter(|s| !s.is_empty()).context("invalid Codex thread id")?;
            if ids.len() == THREADS_LOOKED_AT || ids.iter().any(|seen| seen == id) {
                anyhow::bail!("incomplete list of loaded Codex threads");
            }
            ids.push(id.to_owned());
        }
        cursor = listed.get("nextCursor").cloned().unwrap_or(Value::Null);
        if cursor.is_null() {
            break;
        }
        if page.is_empty() || ids.len() == THREADS_LOOKED_AT {
            anyhow::bail!("incomplete list of loaded Codex threads");
        }
    }
    // A partial scan could make several threads look like a unique match.
    let reads = ids.iter().map(|id| ("thread/read", json!({ "threadId": id }))).collect();
    let replies = daemon.call_all(reads, OWNERS_WAIT)?;
    let mut threads = Vec::new();
    for (id, read) in ids.iter().zip(replies) {
        let read = read.context("incomplete Codex thread metadata")?;
        let thread = &read["thread"];
        if thread["id"].as_str() != Some(id.as_str()) {
            anyhow::bail!("mismatched Codex thread id");
        }
        // A sub-agent's thread names its parent in its source.
        if thread["source"].is_object() || thread["ephemeral"].as_bool() == Some(true) {
            continue;
        }
        threads.push(thread.clone());
    }
    // Whose each is, where the pane's Codex can be told by its ports.
    let owners = if ports.is_empty() || threads.is_empty() {
        Vec::new()
    } else {
        let calls = threads
            .iter()
            .map(|thread| {
                let params = json!({ "threadId": thread["id"], "serverName": UI_SERVER, "detail": "toolsAndAuthOnly" });
                ("mcpServerStatus/list", params)
            })
            .collect();
        let listed = daemon.call_all(calls, OWNERS_WAIT)?;
        if listed.iter().any(|reply| reply.as_ref().and_then(|v| v["data"].as_array()).is_none()) {
            anyhow::bail!("incomplete Codex UI ownership information");
        }
        listed.iter().map(|listed| owner_of(listed.as_ref(), ports)).collect()
    };
    Ok(candidates(threads, &owners, cwd))
}

/// A terminal can keep serving a thread it left with /new or /resume.
/// Neither turn activity nor recency identifies what it is showing.
fn candidates(threads: Vec<Value>, owners: &[Owner], cwd: Option<&Path>) -> Vec<Found> {
    let owner = |at: usize| owners.get(at).copied().unwrap_or(Owner::Unknown);
    let mut served = Vec::new();
    let mut here = Vec::new();
    for (at, thread) in threads.into_iter().enumerate() {
        match owner(at) {
            Owner::Pane(pid) => served.push((thread, Some(pid))),
            Owner::Other => {}
            Owner::Unknown => {
                let started_here = match (cwd, thread["cwd"].as_str()) {
                    (Some(cwd), Some(theirs)) => same_dir(cwd, Path::new(theirs)),
                    _ => false,
                };
                if started_here {
                    here.push((thread, None));
                }
            }
        }
    }
    let choices = if served.is_empty() { here } else { served };
    choices.into_iter().map(|(thread, ui_pid)| Found {
        id: thread["id"].as_str().unwrap_or_default().to_string(),
        ui_pid,
        name: thread["name"].as_str().map(str::to_string),
        status: thread["status"].clone(),
        preview: head(thread["preview"].as_str().unwrap_or_default(), 160),
        path: thread["path"].as_str().map(PathBuf::from),
    }).collect()
}

/// The alternatives the person saw (or the only UI match). A new one
/// arriving after /resume calls for another choice, even with the same PID.
struct Selection {
    offered: HashMap<String, Option<u32>>,
    question: Option<String>,
}

impl Selection {
    fn new(threads: &[Found]) -> Self {
        let automatic = matches!(threads, [Found { ui_pid: Some(_), .. }]);
        Self {
            offered: threads.iter().map(|t| (t.id.clone(), t.ui_pid)).collect(),
            question: (!automatic).then(|| format!("{}{}:{}", crate::CODEX_PICK, std::process::id(), now())),
        }
    }

    fn confirm(&self, threads: Vec<Found>, id: &str) -> Option<Found> {
        if threads.iter().any(|t| self.offered.get(&t.id) != Some(&t.ui_pid)) {
            return None;
        }
        threads.into_iter().find(|t| t.id == id)
    }

    fn recheck(
        &self,
        daemon: &mut Daemon,
        target: &Target,
        mut ports: impl FnMut() -> Option<Vec<(u16, u32)>>,
        id: &str,
    ) -> Option<Found> {
        let listening = ports();
        if SEES_PANE_PROCESSES && listening.is_none() {
            return None;
        }
        let threads = find_threads(daemon, target.cwd.as_deref(), listening.as_deref().unwrap_or_default()).ok()?;
        // Discovery buffers notifications for the event loop. Do not write
        // ahead of a close received while waiting for the daemon.
        if daemon.later.iter().any(|input| matches!(input, Input::Agent(message)
            if message["method"] == "thread/closed" && message["params"]["threadId"] == id))
        {
            return None;
        }
        let found = self.confirm(threads, id)?;
        // A folder match has no watched UI. Check the original pane
        // processes again after the daemon's blocking discovery calls.
        if SEES_PANE_PROCESSES && found.ui_pid.is_none() && ports().is_none() {
            return None;
        }
        Some(found)
    }
}

/// Reuse the phone's single-choice card. Only the id identifies a
/// conversation, including when titles are identical.
fn choose(daemon: &mut Daemon, out: &Out, question: &str, threads: &[Found]) -> Result<Option<String>> {
    let options = threads.iter().map(|t| QuestionOption {
        label: t.id.clone(),
        // A shared folder alone does not entitle the pane to previews.
        description: match t.ui_pid {
            Some(_) => head(t.name.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or(&t.preview), 160),
            None => String::new(),
        },
    }).collect();
    out.send(&Ev::Ask { ask: Ask {
        id: question.into(),
        kind: AskKind::Question,
        network_access: false,
        cancel_turn: false,
        body: String::new(),
        reason: None,
        cwd: None,
        choices: vec![Choice::Accept],
        questions: vec![Question {
            question: "Check the conversation ID in the terminal and choose which Codex chat to open.".into(),
            header: String::new(),
            options,
            multi: false,
        }],
    }})?;
    while let Some(Some(input)) = daemon.next(None) {
        match input {
            Input::Op(Op::PickCodex { ask, thread }) if ask == question => {
                if threads.iter().any(|t| t.id == thread) {
                    return Ok(Some(thread));
                }
                out.refused("choose one of the listed Codex conversations")?;
            }
            // Older clients answer ordinary questions and then automatically
            // flush their outbox with the newly announced binding.
            Input::Op(Op::Answer { ask, .. }) if ask == question => {
                out.error(Some(Need::CodexThread), "Update ThinkTerm on the phone to choose a Codex conversation.")?;
                return Ok(None);
            }
            Input::Op(_) => out.refused("choose a Codex conversation first")?,
            Input::Agent(_) => {}
            Input::AgentGone(why) => anyhow::bail!("the Codex daemon went away: {why}"),
            Input::ClientGone => break,
        }
    }
    Ok(None)
}

fn state_of(status: &Value) -> AgentState {
    match status["type"].as_str() {
        Some("active") => {
            let flags = status["activeFlags"].as_array();
            if flags.is_some_and(|flags| !flags.is_empty()) {
                AgentState::Blocked
            } else {
                AgentState::Working
            }
        }
        _ => AgentState::Idle,
    }
}

/// What the bridge holds of the joined thread.
struct Chat {
    thread: String,
    joined: bool,
    turn: Option<String>,
    state: AgentState,
    /// The cursor to the turns before those sent.
    older: Option<Value>,
    /// What is being asked, by the ask's id: the request's own id (a number
    /// or a string), the ask, and how it is answered.
    asks: HashMap<String, (Value, Ask, Answering)>,
    /// Files of the changes seen, by item, to say which an approval is for.
    edits: HashMap<String, Vec<String>>,
    /// What each request in flight was for.
    pending: HashMap<u64, Pending>,
    /// The model the thread talks to, and how hard it thinks.
    model: Option<String>,
    effort: Option<String>,
    /// The models it could talk to.
    models: Vec<ModelChoice>,
    /// A model (and effort) asked for here: Codex takes it with the next
    /// turn started.
    next: Option<(String, Option<String>)>,
    /// History left out of the last page sent to fit it in a line: older
    /// than the page, and newer than what `older` points to, so sent first
    /// when more is asked for.
    held: Vec<Item>,
    /// The skills Codex has where the pane is, enabled, as `$name` takes
    /// them in.
    skills: Vec<Skill>,
    /// Where skills are looked for.
    cwd: Option<PathBuf>,
    /// What the agent is writing now, as far as it has come: its item,
    /// the words, when they were last sent, and whether more came since.
    writing: Option<Writing>,
    /// How full the context is: read from the thread's file, once Codex
    /// says where that is, and from what it reports as turns go on.
    rollout: Rollout,
    /// How long the turns read worked (`Ev::Worked`): each said after the
    /// page holding what it follows.
    worked: Vec<Ev>,
    /// When the items read came about (`Ev::Times`), said after the page
    /// holding them.
    times: Vec<(String, u64)>,
    /// The last item sent, which a turn that ends is said to have worked
    /// after.
    last_item: Option<String>,
}

struct Writing {
    id: String,
    text: String,
    sent: Instant,
    owed: bool,
    /// What it thinks, not what it says.
    thinking: bool,
    /// For thinking: from its summary (rather than the reasoning itself,
    /// which a summary takes the place of), and the part of it written now.
    summary: bool,
    part: Option<u64>,
}

/// A skill, as `skills/list` gives it.
#[derive(Clone, Debug, PartialEq)]
struct Skill {
    name: String,
    path: String,
    description: String,
}

impl Writing {
    fn new(id: &str, text: &str, thinking: bool, summary: bool, part: Option<u64>) -> Self {
        Writing {
            id: id.to_string(),
            text: text.to_string(),
            // The first words go at once.
            sent: Instant::now().checked_sub(WRITING_EVERY).unwrap_or_else(Instant::now),
            owed: false,
            thinking,
            summary,
            part,
        }
    }
}

impl Chat {
    /// More of what the agent writes: sent as it grows, a few times a
    /// second.
    fn wrote(&mut self, out: &Out, id: &str, delta: &str) -> Result<()> {
        match &mut self.writing {
            Some(writing) if writing.id == id => writing.text.push_str(delta),
            _ => self.writing = Some(Writing::new(id, delta, false, false, None)),
        }
        self.grew(out)
    }

    /// More of what the agent thinks: of its summary, or of the reasoning
    /// itself, `part` the summary's part (or the reasoning's) it is in.
    /// The summary is what is shown once whole, so it is what is shown as it
    /// comes: reasoning goes only until a summary begins.
    fn thought(&mut self, out: &Out, id: &str, delta: &str, summary: bool, part: Option<u64>) -> Result<()> {
        match &mut self.writing {
            Some(writing) if writing.id == id && writing.thinking => {
                if summary && !writing.summary {
                    *writing = Writing::new(id, delta, true, true, part);
                } else if summary == writing.summary {
                    // A new part goes after a blank line, as when whole.
                    if part != writing.part && !writing.text.trim().is_empty() {
                        writing.text.push_str("\n\n");
                    }
                    writing.part = part;
                    writing.text.push_str(delta);
                } else {
                    return Ok(());
                }
            }
            _ => self.writing = Some(Writing::new(id, delta, true, summary, part)),
        }
        self.grew(out)
    }

    /// What was written goes now if it is due, else when it is.
    fn grew(&mut self, out: &Out) -> Result<()> {
        let due = self.writing.as_ref().is_some_and(|w| w.sent.elapsed() >= WRITING_EVERY);
        if due {
            self.send_writing(out)?;
        } else if let Some(writing) = &mut self.writing {
            writing.owed = true;
        }
        Ok(())
    }

    /// How long until what was written and not sent is due.
    fn writing_due(&self) -> Option<Duration> {
        self.writing
            .as_ref()
            .filter(|w| w.owed)
            .map(|w| WRITING_EVERY.saturating_sub(w.sent.elapsed()))
    }

    /// The turn is over: what was being written is all there is of it,
    /// sent as whole (a stopped turn's message never completes).
    fn end_writing(&mut self, out: &Out) -> Result<()> {
        let Some(writing) = self.writing.take() else {
            return Ok(());
        };
        if writing.text.trim().is_empty() {
            return Ok(());
        }
        let (id, text) = (writing.id, head(&writing.text, TEXT_KEPT));
        self.last_item = Some(id.clone());
        out.send(&Ev::item(if writing.thinking { Item::Thinking { id, text } } else { Item::Text { id, text } }))?;
        Ok(())
    }

    fn send_writing(&mut self, out: &Out) -> Result<()> {
        let Some(writing) = &mut self.writing else {
            return Ok(());
        };
        writing.sent = Instant::now();
        writing.owed = false;
        if writing.text.trim().is_empty() {
            return Ok(());
        }
        let (id, text) = (writing.id.clone(), head(&writing.text, TEXT_KEPT));
        out.send(&Ev::partial(if writing.thinking { Item::Thinking { id, text } } else { Item::Text { id, text } }))?;
        Ok(())
    }

    /// How full the context is now, read on from the thread's file.
    fn send_context(&mut self, out: &Out) -> Result<()> {
        self.rollout.read_on();
        out.send(&Ev::Context {
            context: self.rollout.info(),
        })?;
        Ok(())
    }

    /// The commands the chat offers: Codex's own it runs, then the skills.
    fn commands(&self) -> Ev {
        let own = OWN_COMMANDS.iter().map(|(name, description, args)| CommandInfo {
            name: name.to_string(),
            description: description.to_string(),
            args: args.map(str::to_string),
            kind: Some(CommandKind::Command),
        });
        let skills = self.skills.iter().map(|skill| CommandInfo {
            name: format!("${}", skill.name),
            description: skill.description.clone(),
            // What the skill is for follows it.
            args: Some(String::new()),
            kind: Some(CommandKind::Skill),
        });
        Ev::Commands {
            commands: own.chain(skills).collect(),
        }
    }

    fn list_skills(&mut self, daemon: &mut Daemon) -> Result<()> {
        let id = daemon.request("skills/list", self.skills_params())?;
        self.pending.insert(id, Pending::Skills);
        Ok(())
    }

    fn skills_params(&self) -> Value {
        match &self.cwd {
            Some(cwd) => json!({ "cwds": [cwd], "forceReload": true }),
            None => json!({ "forceReload": true }),
        }
    }

    fn models(&self) -> Ev {
        Ev::Models {
            current: self.model.clone(),
            effort: self.effort.clone(),
            models: self.models.clone(),
        }
    }

    /// A turn of its own for `input`, on the model asked for here if one
    /// was.
    fn start(&mut self, daemon: &mut Daemon, input: Value) -> Result<()> {
        let mut params = json!({ "threadId": self.thread, "input": input });
        let choice = self.next.take();
        if let Some((model, effort)) = &choice {
            params["model"] = json!(model);
            if let Some(effort) = effort {
                params["effort"] = json!(effort);
            }
        }
        let id = daemon.request("turn/start", params)?;
        self.pending.insert(id, Pending::Start(choice));
        Ok(())
    }

    /// A page of history, then how long its turns worked.
    fn send_page(&mut self, out: &Out, items: Vec<Item>, reset: bool) -> Result<()> {
        let (items, more) = self.page(items);
        let ids: std::collections::HashSet<&str> = items.iter().map(Item::id).collect();
        let worked: Vec<&Ev> = self
            .worked
            .iter()
            .filter(|ev| matches!(ev, Ev::Worked { after, .. } if ids.contains(after.as_str())))
            .collect();
        out.send(&Ev::History {
            items: items.clone(),
            more,
            reset,
        })?;
        for ev in worked {
            out.send(ev)?;
        }
        let times: Vec<(String, u64)> = self.times.iter().filter(|(id, _)| ids.contains(id.as_str())).cloned().collect();
        if !times.is_empty() {
            out.send(&Ev::Times { times })?;
        }
        Ok(())
    }

    /// A page of history as one line holds it, the rest held back for
    /// the next ask: `(items, more)`.
    fn page(&mut self, items: Vec<Item>) -> (Vec<Item>, bool) {
        let (held, page) = super::split_history(items);
        self.held = held;
        let more = !self.held.is_empty() || self.older.is_some();
        (page, more)
    }

    /// What is still asked, said again after history from the start, which
    /// a client takes to answer all asks of before.
    fn ask_again(&self, out: &Out) -> Result<()> {
        for (_, ask, _) in self.asks.values() {
            out.send(&Ev::Ask { ask: ask.clone() })?;
        }
        Ok(())
    }
}

enum Pending {
    /// A turn started, with the model asked for here it took, put back to
    /// go with the next one when this one is refused.
    Start(Option<(String, Option<String>)>),
    /// A steer, and what it said, sent again as a turn of its own when the
    /// turn it was for has ended meanwhile.
    Steer(Value),
    Interrupt,
    /// History before the cursor, which goes back for another try when
    /// the request fails.
    Older(Value),
    Join,
    Skills,
    /// The plan's usage limits, read as the chat opens.
    Limits,
    /// One of Codex's own commands, run from the chat: refused or not.
    Command,
}

pub fn run(target: &Target, input: impl BufRead + Send + 'static, out: Out) -> Result<()> {
    // Where a pane's processes can be seen, one with no Codex in it has no
    // conversation to follow. A thread found by its folder would be one a
    // client that quit left loaded in the daemon, which no terminal shows:
    // a chat opening again after its Codex quit would take it, and send
    // what it held into it.
    let mut matched = target.clone();
    let recover_folder = cfg!(windows) && target.cwd.is_none();
    let (mut seen, original) = {
        let procs = super::pane_procs(target, PROGRAMS);
        if recover_folder {
            matched.cwd = pane_folder(&procs);
        }
        (Some(ui_ports(&procs)), procs.iter().map(|p| p.pid).collect::<Vec<_>>())
    };
    if SEES_PANE_PROCESSES && seen == Some(None) {
        out.error(Some(Need::CodexThread), "Codex is not running in this pane")?;
        return Ok(());
    }
    let place = super::Place::new(matched.cwd.clone());
    let mut daemon = match connect(target, input, &out, place.clone()) {
        Ok(daemon) => daemon,
        Err(err) => {
            out.error(Some(Need::CodexDaemon), format!("{err:#}"))?;
            return Ok(());
        }
    };
    let ports = || seen.take().unwrap_or_else(|| {
        let procs = super::pane_procs(target, PROGRAMS);
        // A folder match has no UI owner to watch. A replacement process
        // must not inherit the previous process's selection.
        if procs.len() != original.len() || procs.iter().any(|p| !original.contains(&p.pid)) {
            return None;
        }
        ui_ports(&procs)
    });
    let result = open_chat(&mut daemon, &mut matched, &out, recover_folder.then_some(&place), ports);
    daemon.close();
    result
}

fn open_chat(
    daemon: &mut Daemon,
    target: &mut Target,
    out: &Out,
    recover_folder: Option<&super::Place>,
    mut ports: impl FnMut() -> Option<Vec<(u16, u32)>>,
) -> Result<()> {
    let mut threads = match current_threads(daemon, target.cwd.as_deref(), &mut ports) {
        Ok(threads) => threads,
        Err(_) => {
            out.error(Some(Need::CodexThread), crate::CODEX_UNCERTAIN)?;
            return Ok(());
        }
    };
    if threads.is_empty() {
        out.error(Some(Need::CodexThread), "no Codex conversation loaded for this pane")?;
        return Ok(());
    }
    let selection = Selection::new(&threads);
    let found = if let Some(question) = &selection.question {
        let Some(id) = choose(daemon, out, question, &threads)? else { return Ok(()) };
        let Some(found) = selection.recheck(daemon, target, &mut ports, &id) else {
            out.error(Some(Need::CodexThread), crate::CODEX_UNCERTAIN)?;
            return Ok(());
        };
        found
    } else {
        threads.pop().expect("unique UI match")
    };
    if let Some(place) = recover_folder.filter(|_| found.ui_pid.is_some()) {
        // A confirmed UI can disambiguate multiple processes.
        place.use_process_folder(found.ui_pid);
        target.cwd = place.get();
    }
    follow(daemon, found, target, out, selection, ports)
}

/// A current phone retires this channel on Conversation. Older clients
/// skip that event and need CodexThread to stop automatic retries.
fn conversation_closed(out: &Out) -> Result<()> {
    out.send(&Ev::Conversation { id: String::new() })?;
    out.error(Some(Need::CodexThread), "the Codex conversation closed")?;
    Ok(())
}

fn ui_left(ui: Option<&Watched>, out: &Out) -> Result<bool> {
    if ui.is_some_and(|ui| !ui.runs()) {
        conversation_closed(out)?;
        return Ok(true);
    }
    Ok(false)
}

fn follow(
    daemon: &mut Daemon,
    found: Found,
    target: &Target,
    out: &Out,
    selection: Selection,
    mut ports: impl FnMut() -> Option<Vec<(u16, u32)>>,
) -> Result<()> {
    let ui = found.ui_pid.map(Watched::new);
    let ui = ui.as_ref();
    if ui_left(ui, out)? {
        return Ok(());
    }
    // A pane can run successive Codex clients against the same daemon.
    // Only the thread id identifies a conversation across bridge openings.
    // Not a Binding: a phone from before this would clear the chat on it,
    // and with it what was typed while the channel opened.
    let binding = format!("codex:{}", found.id);
    out.send(&Ev::Conversation { id: binding.clone() })?;
    if let Some(id) = &selection.question {
        out.send(&Ev::Resolved { id: id.clone() })?;
    }
    let has_history = found.path.is_some() || !found.preview.is_empty();
    let mut chat = Chat {
        thread: found.id,
        joined: false,
        turn: None,
        state: state_of(&found.status),
        older: None,
        asks: HashMap::new(),
        edits: HashMap::new(),
        pending: HashMap::new(),
        model: None,
        effort: None,
        models: Vec::new(),
        next: None,
        held: Vec::new(),
        skills: Vec::new(),
        cwd: target.cwd.clone(),
        writing: None,
        rollout: Rollout::new(found.path),
        worked: Vec::new(),
        times: Vec::new(),
        last_item: None,
    };
    // A thread whose first turn has not run has nothing on disk yet and
    // cannot be joined; it is joined as soon as it starts.
    match daemon.call("thread/resume", json!({ "threadId": chat.thread, "excludeTurns": true })) {
        Ok(resumed) => {
            if resumed["thread"]["id"].as_str().is_some_and(|id| id != chat.thread) {
                out.error(Some(Need::CodexThread), crate::CODEX_UNCERTAIN)?;
                return Ok(());
            }
            chat.joined = true;
            settings_of(&mut chat, &resumed);
        }
        // A failed resume of an existing conversation must not look
        // like a blank thread ready for its first message.
        Err(_) if has_history => {
            out.error(Some(Need::CodexThread), crate::CODEX_UNCERTAIN)?;
            return Ok(());
        }
        Err(err) => log::info!("agent chat: not joined yet: {err:#}"),
    }
    let turns = if chat.joined {
        history(daemon, &chat.thread, None)?
    } else {
        Turns {
            items: Vec::new(),
            older: None,
            running: None,
            worked: Vec::new(),
            times: Vec::new(),
        }
    };
    if ui_left(ui, out)? {
        return Ok(());
    }
    out.send(&Ev::Hello {
        protocol: crate::PROTOCOL,
        agent: "codex".into(),
        title: found.name,
        guessed: false,
    })?;
    chat.older = turns.older;
    chat.turn = turns.running;
    chat.worked = turns.worked;
    chat.times = turns.times;
    chat.send_page(out, turns.items, true)?;
    out.send(&Ev::State {
        state: chat.state,
        since: None,
    })?;
    // Show the conversation before waiting on the model and skill lists.
    match daemon.call("model/list", json!({})) {
        Ok(listed) => chat.models = models_of(&listed),
        Err(err) => log::info!("agent chat: no models: {err:#}"),
    }
    match daemon.call("skills/list", chat.skills_params()) {
        Ok(listed) => chat.skills = skills_of(&listed),
        Err(err) => log::info!("agent chat: no skills: {err:#}"),
    }
    out.send(&chat.models())?;
    out.send(&chat.commands())?;
    chat.send_context(out)?;
    // The plan's usage limits: read once, then told as they change. An
    // account with none (an API key), or a Codex that cannot say, leaves
    // them out. The thread's provider is asked once it is loaded.
    let params = if chat.joined {
        json!({ "threadId": chat.thread, "excludeResetCreditDetails": true })
    } else {
        json!({ "excludeResetCreditDetails": true })
    };
    let id = daemon.request("account/rateLimits/read", params)?;
    chat.pending.insert(id, Pending::Limits);

    let mut check_at = Instant::now();
    loop {
        let check = ui.map(|_| check_at.saturating_duration_since(Instant::now()));
        let wait = chat.writing_due().into_iter().chain(check).min();
        let Some(input) = daemon.next(wait) else { break };
        // Also check before forwarding a command, even if the terminal
        // exited and restarted between two mux status updates.
        if Instant::now() >= check_at || matches!(input, Some(Input::Op(_))) {
            if ui_left(ui, out)? {
                break;
            }
            check_at = Instant::now() + UI_CHECK;
        }
        let Some(input) = input else {
            if chat.writing_due() == Some(Duration::ZERO) {
                chat.send_writing(out)?;
            }
            continue;
        };
        // Check at the point of use, not on a timer or on every streamed
        // reply. A failed steer can itself issue a second write (turn/start).
        let writing = match &input {
            Input::Op(Op::Send { binding: sent, .. } | Op::SetModel { binding: sent, .. }) => {
                if sent.as_ref().map_or(selection.question.is_some(), |id| id != &binding) {
                    out.refused("the Codex conversation changed")?;
                    continue;
                }
                true
            }
            Input::Op(Op::Answer { .. } | Op::Interrupt) => true,
            Input::Agent(message) if message.get("error").is_some() && message.get("method").is_none() => {
                matches!(message["id"].as_u64().and_then(|id| chat.pending.get(&id)), Some(Pending::Steer(_)))
            }
            _ => false,
        };
        if writing && selection.recheck(daemon, target, &mut ports, &chat.thread).is_none() {
            out.error(Some(Need::CodexThread), crate::CODEX_UNCERTAIN)?;
            break;
        }
        if writing && ui_left(ui, out)? {
            break;
        }
        let going = match input {
            Input::ClientGone => false,
            Input::AgentGone(why) => {
                out.error(Some(Need::CodexDaemon), format!("the Codex daemon went away: {why}"))?;
                false
            }
            Input::Op(op) => {
                handle_op(daemon, &mut chat, out, op)?;
                true
            }
            Input::Agent(message) => handle_message(daemon, &mut chat, out, message)?,
        };
        if !going {
            break;
        }
    }
    Ok(())
}

/// Turns before `cursor` (the latest without one): as items oldest first,
/// the cursor to those before them, and the turn still running, if one is.
fn history(daemon: &mut Daemon, thread: &str, cursor: Option<Value>) -> Result<Turns> {
    let listed = daemon.call(
        "thread/turns/list",
        json!({
            "threadId": thread,
            "limit": TURNS_AT_ONCE,
            "sortDirection": "desc",
            "itemsView": "full",
            "cursor": cursor.unwrap_or(Value::Null),
        }),
    )?;
    Ok(turns_to_items(&listed))
}

struct Turns {
    items: Vec<Item>,
    older: Option<Value>,
    running: Option<String>,
    /// How long each turn that ended worked (`Ev::Worked`), after its
    /// last item.
    worked: Vec<Ev>,
    /// When each item came about, as its turn tells (`Ev::Times`).
    times: Vec<(String, u64)>,
}

fn turns_to_items(listed: &Value) -> Turns {
    let mut turns: Vec<&Value> = listed["data"].as_array().into_iter().flatten().collect();
    // Newest first as listed: the first may be the one running.
    let running = turns
        .first()
        .filter(|turn| turn["status"].as_str() == Some("inProgress"))
        .and_then(|turn| turn["id"].as_str())
        .map(str::to_string);
    turns.reverse();
    let mut items = Vec::new();
    let mut worked = Vec::new();
    let mut times = Vec::new();
    for turn in turns {
        let first = items.len();
        // Codex keeps no time of each item, only its turn's: what was said
        // when it began, what came of it when it ended.
        let (began, ended) = (turn["startedAt"].as_u64(), turn["completedAt"].as_u64());
        for item in turn["items"].as_array().into_iter().flatten() {
            if let Some(item) = to_item(item) {
                let at = if matches!(item, Item::User { .. }) { began } else { ended.or(began) };
                if let Some(at) = at {
                    times.push((item.id().to_string(), at));
                }
                items.push(item);
            }
        }
        if let Some(note) = turn_note(turn) {
            items.push(note);
        }
        if let (Some(last), Some((id, seconds))) = (items[first..].last(), worked_of(turn)) {
            worked.push(Ev::Worked {
                id,
                after: last.id().to_string(),
                seconds,
                speed: None,
            });
        }
    }
    let older = listed.get("nextCursor").filter(|c| !c.is_null()).cloned();
    Turns {
        items,
        older,
        running,
        worked,
        times,
    }
}

/// How long a turn that ended worked, as Codex timed it: the id its
/// note goes by, and the seconds.
fn worked_of(turn: &Value) -> Option<(String, u64)> {
    let id = turn["id"].as_str()?;
    let ms = turn["durationMs"].as_u64().or_else(|| {
        let (start, end) = (turn["startedAt"].as_u64()?, turn["completedAt"].as_u64()?);
        end.checked_sub(start).map(|seconds| seconds * 1000)
    })?;
    Some((format!("{id}-worked"), ms / 1000))
}

/// How a turn ended, when it did not simply end.
fn turn_note(turn: &Value) -> Option<Item> {
    let id = format!("{}-end", turn["id"].as_str()?);
    match turn["status"].as_str()? {
        "interrupted" => Some(Item::Note {
            id,
            note: NoteKind::Interrupted,
            text: String::new(),
        }),
        "failed" => Some(Item::Note {
            id,
            note: NoteKind::Failed,
            text: turn["error"]["message"].as_str().unwrap_or_default().to_string(),
        }),
        _ => None,
    }
}

fn handle_op(daemon: &mut Daemon, chat: &mut Chat, out: &Out, op: Op) -> Result<()> {
    match op {
        Op::Send { text, attachments, .. } => {
            if text.trim().is_empty() && attachments.is_empty() {
                return Ok(());
            }
            if attachments.is_empty() && own_command(daemon, chat, out, &text)? {
                return Ok(());
            }
            let input = user_input(&text, &attachments, &chat.skills);
            match chat.turn.clone() {
                Some(turn) => {
                    let id = daemon.request(
                        "turn/steer",
                        json!({ "threadId": chat.thread, "expectedTurnId": turn, "input": input.clone() }),
                    )?;
                    chat.pending.insert(id, Pending::Steer(input));
                }
                None => chat.start(daemon, input)?,
            }
        }
        Op::SetModel { model, effort, .. } => {
            if !chat.models.is_empty() && !chat.models.iter().any(|known| known.id == model) {
                out.refused(format!("Codex has no model {model}"))?;
                return Ok(());
            }
            chat.next = Some((model.clone(), effort.clone()));
            chat.model = Some(model);
            chat.effort = effort;
            out.send(&chat.models())?;
        }
        Op::Interrupt => match chat.turn.clone() {
            Some(turn) => {
                let id = daemon.request("turn/interrupt", json!({ "threadId": chat.thread, "turnId": turn }))?;
                chat.pending.insert(id, Pending::Interrupt);
            }
            None => out.refused("nothing is running")?,
        },
        Op::Answer {
            ask,
            choice,
            answers,
            selections,
        } => {
            let answered = chat.asks.get(&ask).map(|(request, asked, answering)| {
                answer_of(asked, answering, choice, answers, selections)
                    .map(|result| json!({ "id": request, "result": result }))
            });
            match answered {
                Some(Ok(reply)) => {
                    daemon.send(&reply)?;
                    chat.asks.remove(&ask);
                    out.send(&Ev::Resolved { id: ask })?;
                }
                // Still asked: it may be answered again.
                Some(Err(why)) => out.refused(why)?,
                None => out.refused("that question is no longer asked")?,
            }
        }
        // What the last page left out goes first: it is newer than the
        // turns before it.
        Op::Older if !chat.held.is_empty() => {
            let held = std::mem::take(&mut chat.held);
            chat.send_page(out, held, false)?;
        }
        Op::Older => match chat.older.take() {
            Some(cursor) => {
                // Asked and answered in the loop: history is long to read.
                let id = daemon.request(
                    "thread/turns/list",
                    json!({
                        "threadId": chat.thread,
                        "limit": TURNS_AT_ONCE,
                        "sortDirection": "desc",
                        "itemsView": "full",
                        "cursor": cursor.clone(),
                    }),
                )?;
                chat.pending.insert(id, Pending::Older(cursor));
            }
            None => out.send(&Ev::History {
                items: Vec::new(),
                more: false,
                reset: false,
            })?,
        },
        Op::Install => out.refused("Codex needs nothing installed")?,
        Op::Reload => out.refused("Codex has no extension to load")?,
        Op::Task { .. } => out.refused("Codex tells of no workflow runs")?,
        Op::PickCodex { .. } => out.refused("the Codex conversation was already chosen")?,
        // Answered where ops are read (`read_ops`).
        Op::Open { .. } => {}
    }
    Ok(())
}

/// Returns whether the chat goes on.
fn handle_message(daemon: &mut Daemon, chat: &mut Chat, out: &Out, message: Value) -> Result<bool> {
    let method = message.get("method").and_then(Value::as_str);
    let id = message.get("id").cloned();
    match (method, id) {
        // The answer to a request made from the loop.
        (None, Some(id)) => {
            let Some(pending) = id.as_u64().and_then(|id| chat.pending.remove(&id)) else {
                return Ok(true);
            };
            let error = message
                .get("error")
                .map(|e| e["message"].as_str().unwrap_or("refused").to_string());
            match (pending, error) {
                (Pending::Steer(input), Some(_)) => {
                    // The turn ended before the words reached it: they
                    // start a turn of their own.
                    chat.start(daemon, input)?;
                }
                (Pending::Older(_), None) => {
                    let turns = turns_to_items(&message["result"]);
                    chat.older = turns.older;
                    chat.worked.extend(turns.worked);
                    chat.times.extend(turns.times);
                    chat.send_page(out, turns.items, false)?;
                }
                (Pending::Older(cursor), Some(err)) => {
                    chat.older = Some(cursor);
                    out.refused(err)?;
                }
                (Pending::Join, None) => {
                    if message["result"]["thread"]["id"].as_str().is_some_and(|id| id != chat.thread) {
                        out.error(Some(Need::CodexThread), crate::CODEX_UNCERTAIN)?;
                        return Ok(false);
                    }
                    chat.joined = true;
                    if let Some(path) = message["result"]["thread"]["path"].as_str() {
                        chat.rollout.found(PathBuf::from(path));
                    }
                    settings_of(chat, &message["result"]);
                    out.send(&chat.models())?;
                    let turns = history(daemon, &chat.thread, None)?;
                    chat.older = turns.older;
                    if chat.turn.is_none() {
                        chat.turn = turns.running;
                    }
                    chat.worked = turns.worked;
                    chat.times = turns.times;
                    chat.send_page(out, turns.items, true)?;
                    chat.ask_again(out)?;
                }
                (Pending::Join, Some(err)) => log::info!("agent chat: joining failed: {err}"),
                (Pending::Skills, None) => {
                    let skills = skills_of(&message["result"]);
                    if skills != chat.skills {
                        chat.skills = skills;
                        out.send(&chat.commands())?;
                    }
                }
                (Pending::Skills, Some(err)) => log::info!("agent chat: no skills: {err}"),
                (Pending::Limits, None) => {
                    // The plan's own, from the view by limit when there is
                    // one: the single one is whichever Codex heard of last.
                    let result = &message["result"];
                    let own = result["rateLimitsByLimitId"].as_object().and_then(|by_id| {
                        by_id
                            .iter()
                            .find(|(id, _)| id.eq_ignore_ascii_case("codex"))
                            .map(|(_, snapshot)| snapshot)
                    });
                    chat.rollout
                        .limits_told(own.unwrap_or(&result["rateLimits"]));
                    chat.send_context(out)?;
                }
                (Pending::Limits, Some(err)) => log::debug!("agent chat: no usage limits: {err}"),
                (Pending::Start(choice), Some(err)) => {
                    // The model asked for goes with the next turn instead,
                    // unless another was asked for meanwhile.
                    if chat.next.is_none() {
                        chat.next = choice;
                    }
                    out.refused(err)?;
                }
                (_, Some(err)) => out.refused(err)?,
                (_, None) => {}
            }
            Ok(true)
        }
        // A request of the daemon's: an approval this chat may answer.
        (Some(method), Some(request)) => {
            let params = &message["params"];
            if params["threadId"].as_str() != Some(chat.thread.as_str()) {
                return Ok(true);
            }
            if let Some((ask, answering)) = ask_of(method, &request, params, &chat.edits) {
                chat.asks
                    .insert(ask.id.clone(), (request, ask.clone(), answering));
                out.send(&Ev::Ask { ask })?;
            }
            Ok(true)
        }
        // Skills changed on disk: of every thread, so said without one.
        (Some("skills/changed"), None) => {
            chat.list_skills(daemon)?;
            Ok(true)
        }
        // The account's, not a thread's: what is told goes over what was.
        (Some("account/rateLimits/updated"), None) => {
            chat.rollout
                .limits_changed(&message["params"]["rateLimits"]);
            chat.send_context(out)?;
            Ok(true)
        }
        (Some(method), None) => {
            let params = &message["params"];
            if params["threadId"].as_str() != Some(chat.thread.as_str()) {
                return Ok(true);
            }
            match method {
                "item/agentMessage/delta" => {
                    if let (Some(id), Some(delta)) = (params["itemId"].as_str(), params["delta"].as_str()) {
                        chat.wrote(out, id, delta)?;
                    }
                }
                "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                    let summary = method == "item/reasoning/summaryTextDelta";
                    if let (Some(id), Some(delta)) = (params["itemId"].as_str(), params["delta"].as_str()) {
                        let part = params[if summary { "summaryIndex" } else { "contentIndex" }].as_u64();
                        chat.thought(out, id, delta, summary, part)?;
                    }
                }
                "item/started" | "item/completed" => {
                    let item = &params["item"];
                    // Written whole: the words as they came are done with.
                    if method == "item/completed" && chat.writing.as_ref().is_some_and(|w| Some(w.id.as_str()) == item["id"].as_str()) {
                        chat.writing = None;
                    }
                    if item["type"].as_str() == Some("fileChange") {
                        if let Some(id) = item["id"].as_str() {
                            let files = item["changes"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|change| changed_path(change, chat.cwd.as_deref()))
                                .collect();
                            chat.edits.insert(id.to_string(), files);
                        }
                    }
                    if let Some(item) = to_item(item) {
                        chat.last_item = Some(item.id().to_string());
                        out.send(&Ev::item(item))?;
                    }
                }
                "turn/started" => {
                    chat.turn = params["turn"]["id"].as_str().map(str::to_string);
                    set_state(chat, out, AgentState::Working)?;
                }
                // What a turn's model call took of the context.
                // The file first: what it holds may be older than this.
                "thread/tokenUsage/updated" => {
                    chat.rollout.read_on();
                    chat.rollout.reported(&params["tokenUsage"]);
                    out.send(&Ev::Context {
                        context: chat.rollout.info(),
                    })?;
                }
                "turn/completed" => {
                    chat.turn = None;
                    chat.end_writing(out)?;
                    chat.send_context(out)?;
                    if let Some(note) = turn_note(&params["turn"]) {
                        chat.last_item = Some(note.id().to_string());
                        out.send(&Ev::item(note))?;
                    }
                    if let (Some(after), Some((id, seconds))) = (chat.last_item.clone(), worked_of(&params["turn"])) {
                        out.send(&Ev::Worked { id, after, seconds, speed: None })?;
                    }
                }
                "thread/status/changed" => {
                    let state = state_of(&params["status"]);
                    if state != AgentState::Working {
                        chat.end_writing(out)?;
                    }
                    set_state(chat, out, state)?;
                    if !chat.joined && state != AgentState::Idle {
                        let id = daemon.request("thread/resume", json!({ "threadId": chat.thread, "excludeTurns": true }))?;
                        chat.pending.insert(id, Pending::Join);
                    }
                }
                "serverRequest/resolved" => {
                    let id = ask_id(&params["requestId"]);
                    if chat.asks.remove(&id).is_some() {
                        out.send(&Ev::Resolved { id })?;
                    }
                }
                "thread/settings/updated" => {
                    settings_of(chat, &params["threadSettings"]);
                    out.send(&chat.models())?;
                }
                "thread/name/updated" => {
                    out.send(&Ev::Title {
                        title: params["threadName"].as_str().map(str::to_string),
                    })?;
                }
                "thread/closed" => {
                    // A replacement thread may already be in the pane.
                    // Let the next opening discover it or report it missing.
                    conversation_closed(out)?;
                    return Ok(false);
                }
                _ => {}
            }
            Ok(true)
        }
        (None, None) => Ok(true),
    }
}

fn set_state(chat: &mut Chat, out: &Out, state: AgentState) -> Result<()> {
    if chat.state != state {
        chat.state = state;
        out.send(&Ev::State {
            state,
            since: Some(now()),
        })?;
    }
    Ok(())
}

/// How an answer to one of the daemon's requests is put.
#[derive(Clone, Debug, PartialEq)]
enum Answering {
    /// `{decision}`: may it run a command, or change files?
    Decision,
    /// `{answers}` by question: the questions' ids, in the order asked.
    Questions(Vec<String>),
    /// `{permissions, scope}`: the permissions asked for, given as asked
    /// or not at all.
    Permissions(Value),
    /// Only in the terminal.
    Terminal,
}

/// What the daemon's request `method` (of id `request`) asks the person,
/// and how it is answered: None for one the chat does not show. `edits`
/// are the files of the changes seen, by item.
fn ask_of(
    method: &str,
    request: &Value,
    params: &Value,
    edits: &HashMap<String, Vec<String>>,
) -> Option<(Ask, Answering)> {
    let ask = |kind, body: String, cwd: Option<&str>, choices| Ask {
        id: ask_id(request),
        kind,
        network_access: false,
        cancel_turn: false,
        body,
        reason: params["reason"].as_str().map(str::to_string),
        cwd: cwd.map(str::to_string),
        choices,
        questions: Vec::new(),
    };
    let approval = || vec![Choice::Accept, Choice::AcceptForSession, Choice::Decline];
    // What a yes lets it do besides, over the sandbox, and where, if that is
    // not on this computer: said after `body`.
    let besides = |mut body: String, more: &str| {
        if !more.is_empty() {
            body.push_str(&format!("\n\nadditional permissions:\n{more}"));
        }
        match params["environmentId"].as_str() {
            None | Some("local") => body,
            Some(other) => format!("{body}\n\nenvironment: {other}"),
        }
    };
    Some(match method {
        "item/commandExecution/requestApproval" => {
            let network = &params["networkApprovalContext"];
            let host = network["host"].as_str().filter(|host| !host.is_empty());
            let more = permissions_asked(&params["additionalPermissions"]);
            let (kind, body) = match host {
                // No command comes with it. Phones through 0.7.1 drop an
                // unknown kind, so keep the full destination in a tool card.
                Some(host) => {
                    let by = network["protocol"].as_str().unwrap_or("network");
                    (AskKind::Tool, format!("network {host} ({by})"))
                }
                None => (
                    AskKind::Command,
                    display_command(params["command"].as_str().unwrap_or_default()),
                ),
            };
            // An explicit list is authoritative even for ordinary commands.
            // The phone has one negative button. Prefer declining without
            // stopping the turn if both negative actions are available.
            let offered = &params["availableDecisions"];
            let mut choices = Vec::new();
            let mut cancel_turn = false;
            if offered.is_null() {
                choices = approval();
            } else if let Some(decisions) = offered.as_array() {
                let can_decline = decisions.iter().any(|d| d == "decline");
                for decision in decisions {
                    let choice = match decision.as_str() {
                        Some("accept") => Choice::Accept,
                        Some("acceptForSession") => Choice::AcceptForSession,
                        Some("decline") => Choice::Decline,
                        Some("cancel") if !can_decline => {
                            cancel_turn = true;
                            Choice::Decline
                        }
                        // Persistent policy changes require the terminal.
                        _ => continue,
                    };
                    if !choices.contains(&choice) {
                        choices.push(choice);
                    }
                }
            }
            let answering = if choices.is_empty() { Answering::Terminal } else { Answering::Decision };
            let mut approval = ask(
                kind,
                besides(cut(&body, ASK_KEPT), &more),
                params["cwd"].as_str(),
                choices,
            );
            approval.network_access = host.is_some();
            approval.cancel_turn = cancel_turn;
            // Older phones understand the negative button only as "Decline".
            // State its effect separately from the command and permissions.
            if cancel_turn {
                let reason = approval.reason.get_or_insert_with(String::new);
                if !reason.is_empty() {
                    reason.push('\n');
                }
                reason.push_str("Declining also stops the current turn.");
            }
            (approval, answering)
        }
        "item/fileChange/requestApproval" => {
            let item = params["itemId"].as_str().unwrap_or_default();
            // The change itself is in the chat over it. One that has not been
            // seen has more to it than is said here.
            let files = edits
                .get(item)
                .filter(|files| !files.is_empty())
                .map_or_else(|| "…".to_string(), |files| files.join("\n"));
            let more = params["grantRoot"]
                .as_str()
                .map_or_else(String::new, |root| format!("write {root}"));
            (
                ask(AskKind::Edit, besides(files, &more), None, approval()),
                Answering::Decision,
            )
        }
        // More than the sandbox lets it do: for the turn, or the session.
        "item/permissions/requestApproval" => (
            ask(
                AskKind::Access,
                besides(permissions_asked(&params["permissions"]), ""),
                params["cwd"].as_str(),
                approval(),
            ),
            Answering::Permissions(params["permissions"].clone()),
        ),
        // Questions to pick an answer of each for are answered here; one
        // to write an answer to, or to keep secret, in the terminal.
        "item/tool/requestUserInput" => {
            let mut ids = Vec::new();
            let mut questions = Vec::new();
            let mut here = true;
            for asked in params["questions"].as_array().into_iter().flatten() {
                let options: Vec<QuestionOption> = asked["options"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|option| {
                        Some(QuestionOption {
                            label: option["label"].as_str()?.to_string(),
                            description: cut(
                                option["description"].as_str().unwrap_or_default(),
                                ASK_KEPT,
                            ),
                        })
                    })
                    .collect();
                here &= !options.is_empty() && asked["isSecret"] != true;
                ids.push(asked["id"].as_str().unwrap_or_default().to_string());
                questions.push(Question {
                    question: cut(asked["question"].as_str().unwrap_or_default(), ASK_KEPT),
                    header: cut(asked["header"].as_str().unwrap_or_default(), ASK_KEPT),
                    options,
                    multi: false,
                });
            }
            here &= !questions.is_empty();
            let mut ask = ask(
                AskKind::Question,
                String::new(),
                None,
                if here {
                    vec![Choice::Accept, Choice::Decline]
                } else {
                    Vec::new()
                },
            );
            ask.reason = None;
            ask.questions = questions;
            (
                ask,
                if here {
                    Answering::Questions(ids)
                } else {
                    Answering::Terminal
                },
            )
        }
        // An MCP server's own form, page or check: what it asks, named by
        // the server, answered in the terminal.
        "mcpServer/elicitation/request" => {
            let said = ["message", "title", "description", "url"]
                .iter()
                .find_map(|key| params[*key].as_str().filter(|said| !said.trim().is_empty()))
                .unwrap_or_default();
            let question = match params["serverName"]
                .as_str()
                .filter(|name| !name.is_empty())
            {
                Some(server) => format!("{server}: {said}"),
                None => said.to_string(),
            };
            let mut ask = ask(AskKind::Question, String::new(), None, Vec::new());
            ask.reason = None;
            ask.questions = vec![Question {
                question: cut(&question, ASK_KEPT),
                header: String::new(),
                options: Vec::new(),
                multi: false,
            }];
            (ask, Answering::Terminal)
        }
        _ => return None,
    })
}

/// What a permission request asks for, a line each, in the words of Codex's
/// own terminal: the network, and the files to read or write (or not to
/// read). `entries` say it all where they are there; `read` and `write` are
/// the older words for the plain paths among them.
fn permissions_asked(asked: &Value) -> String {
    let mut lines = Vec::new();
    if asked["network"]["enabled"] == true {
        lines.push("network".to_string());
    }
    let files = &asked["fileSystem"];
    match files["entries"].as_array() {
        Some(entries) => {
            for entry in entries {
                let path = &entry["path"];
                let target = match path["type"].as_str() {
                    Some("glob_pattern") => {
                        format!("glob {}", path["pattern"].as_str().unwrap_or_default())
                    }
                    Some("special") => special_path(&path["value"]),
                    _ => path["path"].as_str().unwrap_or_default().to_string(),
                };
                lines.push(match entry["access"].as_str().unwrap_or_default() {
                    "deny" => format!("deny read {target}"),
                    access => format!("{access} {target}"),
                });
            }
        }
        None => {
            for access in ["read", "write"] {
                for path in files[access]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    lines.push(format!("{access} {path}"));
                }
            }
        }
    }
    cut(&lines.join("\n"), ASK_KEPT)
}

/// A file a change is made to, as the question whether it may be made names
/// it: with where it goes, if it is moved. One that Codex adds, or moves,
/// goes over what is there.
fn changed_path(change: &Value, cwd: Option<&Path>) -> Option<String> {
    let path = change["path"].as_str()?;
    let kind = &change["kind"];
    Some(match (kind["type"].as_str(), kind["move_path"].as_str()) {
        (_, Some(to)) => format!("{path} → {to}{}", said_of_write(to, cwd)),
        (Some("add"), None) => format!("{path}{}", said_of_write(path, cwd)),
        _ => path.to_string(),
    })
}

/// What a change does to its file, as a diff. Of a new file, or a deleted
/// one, Codex tells what is in it, with no signs.
fn diff_of(change: &Value) -> String {
    let told = change["diff"].as_str().unwrap_or_default();
    let sign = match change["kind"]["type"].as_str() {
        Some("add") => '+',
        Some("delete") => '-',
        _ => return told.to_string(),
    };
    let mut diff = String::with_capacity(told.len() + 2);
    diff.push_str("@@");
    for line in told.lines() {
        diff.push('\n');
        diff.push(sign);
        diff.push_str(line);
    }
    diff
}

/// One of the places Codex names rather than gives a path for, as its own
/// terminal names it, with the folder in it where one is given.
fn special_path(value: &Value) -> String {
    let base = match value["kind"].as_str().unwrap_or_default() {
        "root" => ":root",
        "minimal" => ":minimal",
        "project_roots" | "current_working_directory" => ":workspace_roots",
        "tmpdir" => ":tmpdir",
        "slash_tmp" => "/tmp",
        "unknown" => value["path"].as_str().unwrap_or("unknown"),
        other => other,
    };
    match value["subpath"].as_str().filter(|sub| !sub.is_empty()) {
        Some(sub) => format!("{base}/{sub}"),
        None => base.to_string(),
    }
}

/// The answer to `asked`, answered `choice`, as the daemon takes it; or
/// why it cannot be. `answers` and `selections` are the picks for
/// questions, as an older client and a newer one send them.
fn answer_of(
    asked: &Ask,
    answering: &Answering,
    choice: Choice,
    answers: Vec<String>,
    selections: Vec<Vec<String>>,
) -> Result<Value, &'static str> {
    if !asked.choices.contains(&choice) {
        return Err(match answering {
            Answering::Terminal => "answer it in the terminal",
            _ => "that answer is not offered",
        });
    }
    Ok(match answering {
        Answering::Decision => json!({ "decision": match choice {
            Choice::Accept => "accept",
            Choice::AcceptForSession => "acceptForSession",
            Choice::Decline if asked.cancel_turn => "cancel",
            Choice::Decline => "decline",
        } }),
        // None answered, as Codex's terminal sends a question left so.
        Answering::Questions(ids) if choice == Choice::Decline => json!({
            "answers": ids.iter().map(|id| (id.clone(), json!({ "answers": [] }))).collect::<serde_json::Map<_, _>>()
        }),
        Answering::Questions(ids) => {
            let picks: Vec<String> = if selections.is_empty() {
                answers
            } else {
                selections
                    .into_iter()
                    .map(|picked| match <[String; 1]>::try_from(picked) {
                        Ok([one]) => one,
                        Err(_) => String::new(),
                    })
                    .collect()
            };
            if picks.len() != asked.questions.len() || picks.len() != ids.len() {
                return Err("answer every question");
            }
            let mut by_id = serde_json::Map::new();
            for ((question, id), pick) in asked.questions.iter().zip(ids).zip(picks) {
                if !question.options.iter().any(|option| option.label == pick) {
                    return Err("answer each question with one of its answers");
                }
                by_id.insert(id.clone(), json!({ "answers": [pick] }));
            }
            json!({ "answers": by_id })
        }
        Answering::Permissions(asked_for) => match choice {
            Choice::Accept => json!({ "permissions": asked_for, "scope": "turn" }),
            Choice::AcceptForSession => json!({ "permissions": asked_for, "scope": "session" }),
            Choice::Decline => json!({ "permissions": {}, "scope": "turn" }),
        },
        Answering::Terminal => return Err("answer it in the terminal"),
    })
}

/// A request id as the client sees it.
fn ask_id(request: &Value) -> String {
    match request {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// A Codex thread item as a chat item; `None` for what a chat leaves out.
fn to_item(item: &Value) -> Option<Item> {
    let id = item["id"].as_str()?.to_string();
    Some(match item["type"].as_str()? {
        "userMessage" => {
            let mut said = Vec::new();
            let mut attachments = Vec::new();
            for part in item["content"].as_array().into_iter().flatten() {
                match part["type"].as_str() {
                    Some("text") => said.extend(part["text"].as_str().map(str::to_string)),
                    Some("localImage") => {
                        let path = part["path"].as_str().unwrap_or_default();
                        attachments.push(Attachment {
                            name: paths::file_name(path).to_string(),
                            image: true,
                            path: (!path.is_empty()).then(|| path.to_string()),
                            thumb: super::thumb::of_file(path),
                        });
                    }
                    Some("image") => {
                        let url = part["url"].as_str().or(part["image_url"].as_str()).unwrap_or_default();
                        attachments.push(Attachment {
                            name: "image".into(),
                            image: true,
                            path: None,
                            thumb: super::thumb::of_data_url(url),
                        });
                    }
                    _ => {}
                }
            }
            Item::User {
                id,
                text: said.join("\n"),
                attachments,
            }
        }
        "agentMessage" => {
            let text = item["text"].as_str().unwrap_or_default();
            if text.trim().is_empty() {
                return None;
            }
            Item::Text {
                id,
                text: head(text, TEXT_KEPT),
            }
        }
        "plan" => Item::Text {
            id,
            text: item["text"].as_str().unwrap_or_default().to_string(),
        },
        "reasoning" => {
            let parts = |key: &str| -> Vec<String> {
                item[key]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|part| part.as_str().map(str::to_string))
                    .filter(|part| !part.trim().is_empty())
                    .collect()
            };
            let mut text = parts("summary");
            if text.is_empty() {
                text = parts("content");
            }
            if text.is_empty() {
                return None;
            }
            Item::Thinking {
                id,
                text: head(&text.join("\n\n"), TEXT_KEPT),
            }
        }
        "commandExecution" => {
            let exit = item["exitCode"].as_i64().map(|code| code as i32);
            let status = match item["status"].as_str() {
                Some("inProgress") => Status::Running,
                Some("declined") => Status::Declined,
                Some("failed") => Status::Failed,
                _ if exit.is_some_and(|code| code != 0) => Status::Failed,
                _ => Status::Done,
            };
            let looks = item["commandActions"]
                .as_array()
                .map(|actions| looks_of(actions))
                .unwrap_or_default();
            Item::Command {
                id,
                command: head(&display_command(item["command"].as_str().unwrap_or_default()), TEXT_KEPT),
                status,
                output: tail(item["aggregatedOutput"].as_str().unwrap_or_default(), OUTPUT_KEPT),
                exit,
                looks,
                pictures: Vec::new(),
            }
        }
        "fileChange" => {
            let files = item["changes"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(n, change)| {
                    let diff = diff_of(change);
                    let (added, removed) = crate::diff::count(&diff);
                    FileEdit {
                        path: change["path"].as_str().unwrap_or_default().to_string(),
                        added,
                        removed,
                        // A change of many files shows the diffs of the
                        // first few; the rest are counted.
                        diff: if n < DIFFS_KEPT {
                            cut(&diff, DIFF_KEPT)
                        } else {
                            String::new()
                        },
                    }
                })
                .collect();
            Item::Edit {
                id,
                status: status_of(item["status"].as_str()),
                files,
            }
        }
        "mcpToolCall" => Item::Tool {
            id,
            name: format!(
                "{}.{}",
                item["server"].as_str().unwrap_or_default(),
                item["tool"].as_str().unwrap_or_default()
            ),
            detail: String::new(),
            status: status_of(item["status"].as_str()),
            // What it gave back: a screenshot, a picture it made.
            pictures: super::thumb::pictures_in(&item["result"]),
        },
        "dynamicToolCall" => Item::Tool {
            id,
            name: item["tool"].as_str().unwrap_or_default().to_string(),
            detail: String::new(),
            status: status_of(item["status"].as_str()),
            pictures: super::thumb::pictures_in(&item["contentItems"]),
        },
        "webSearch" => Item::Tool {
            id,
            name: "web_search".into(),
            detail: item["query"].as_str().unwrap_or_default().to_string(),
            status: Status::Done,
            pictures: Vec::new(),
        },
        "imageView" => {
            let path = item["path"].as_str().unwrap_or_default().to_string();
            Item::Tool {
                id,
                name: "view_image".into(),
                pictures: if path.is_empty() { Vec::new() } else { vec![super::thumb::picture_file(&path)] },
                detail: path,
                status: Status::Done,
            }
        }
        "collabAgentToolCall" | "subAgentActivity" => Item::Tool {
            id,
            name: "agent".into(),
            detail: item["agentPath"]
                .as_str()
                .or_else(|| item["prompt"].as_str())
                .map(|text| head(text, 200))
                .unwrap_or_default(),
            status: status_of(item["status"].as_str()),
            pictures: Vec::new(),
        },
        "contextCompaction" => Item::Note {
            id,
            note: NoteKind::Compacted,
            text: String::new(),
        },
        // What a review found, said as the agent's answer.
        "exitedReviewMode" => {
            let text = item["review"].as_str().unwrap_or_default();
            if text.trim().is_empty() {
                return None;
            }
            Item::Text {
                id,
                text: tail(text, TEXT_KEPT),
            }
        }
        _ => return None,
    })
}

fn status_of(status: Option<&str>) -> Status {
    match status {
        Some("inProgress") | Some("running") | Some("pending") => Status::Running,
        Some("failed") | Some("error") => Status::Failed,
        Some("declined") => Status::Declined,
        _ => Status::Done,
    }
}

fn looks_of(actions: &[Value]) -> Vec<Look> {
    let mut looks = Vec::new();
    for action in actions {
        let look = match action["type"].as_str() {
            Some("read") => Look {
                kind: LookKind::Read,
                target: action["name"]
                    .as_str()
                    .or_else(|| action["path"].as_str())
                    .unwrap_or_default()
                    .to_string(),
                // The name shown is the file's name alone: its path opens it.
                path: action["path"].as_str().filter(|p| !p.is_empty()).map(str::to_string),
            },
            Some("search") => Look {
                kind: LookKind::Search,
                target: action["query"]
                    .as_str()
                    .or_else(|| action["path"].as_str())
                    .unwrap_or_default()
                    .to_string(),
                path: None,
            },
            Some("listFiles") => Look {
                kind: LookKind::List,
                target: action["path"].as_str().unwrap_or(".").to_string(),
                path: None,
            },
            // A command that does more than look is shown as itself.
            _ => return Vec::new(),
        };
        looks.push(look);
    }
    looks
}

/// A command of Codex's own, sent as words: run as the terminal would, or
/// said to need the terminal. False for words to send on.
fn own_command(daemon: &mut Daemon, chat: &mut Chat, out: &Out, text: &str) -> Result<bool> {
    let text = text.trim();
    let Some(rest) = text.strip_prefix('/') else {
        return Ok(false);
    };
    let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let args = args.trim();
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == ':') {
        return Ok(false);
    }
    let idle = |out: &Out| -> Result<bool> {
        if chat.turn.is_none() {
            return Ok(true);
        }
        out.refused(format!("/{name} waits until Codex is done (or stopped)"))?;
        Ok(false)
    };
    let (method, params) = match name {
        "compact" => {
            if !idle(out)? {
                return Ok(true);
            }
            ("thread/compact/start", json!({ "threadId": chat.thread }))
        }
        "review" => {
            if !idle(out)? {
                return Ok(true);
            }
            let target = if args.is_empty() {
                json!({ "type": "uncommittedChanges" })
            } else {
                json!({ "type": "custom", "instructions": args })
            };
            ("review/start", json!({ "threadId": chat.thread, "target": target }))
        }
        "rename" => {
            if args.is_empty() {
                out.refused("/rename needs a name")?;
                return Ok(true);
            }
            ("thread/name/set", json!({ "threadId": chat.thread, "name": args }))
        }
        "model" => {
            if args.is_empty() {
                out.refused("/model takes a model's id: pick one from /model in the list")?;
            } else {
                handle_op(
                    daemon,
                    chat,
                    out,
                    Op::SetModel {
                        model: args.to_string(),
                        effort: None,
                        binding: None,
                    },
                )?;
            }
            return Ok(true);
        }
        _ if TERMINAL_COMMANDS.contains(&name) => {
            out.refused(format!("/{name} works in the terminal only"))?;
            return Ok(true);
        }
        _ => return Ok(false),
    };
    let id = daemon.request(method, params)?;
    chat.pending.insert(id, Pending::Command);
    Ok(true)
}

/// The enabled skills `skills/list` gives, of every folder it was asked
/// about, each once.
fn skills_of(listed: &Value) -> Vec<Skill> {
    let mut skills: Vec<Skill> = Vec::new();
    for entry in listed["data"].as_array().into_iter().flatten() {
        for skill in entry["skills"].as_array().into_iter().flatten() {
            if skill["enabled"].as_bool() == Some(false) {
                continue;
            }
            let (Some(name), Some(path)) = (skill["name"].as_str(), skill["path"].as_str()) else {
                continue;
            };
            if skills.iter().any(|known| known.name == name) {
                continue;
            }
            let description = skill["interface"]["shortDescription"]
                .as_str()
                .or(skill["shortDescription"].as_str())
                .or(skill["description"].as_str())
                .unwrap_or_default()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            skills.push(Skill {
                name: name.to_string(),
                path: path.to_string(),
                description: head(&description, DESCRIPTION_KEPT),
            });
        }
    }
    skills
}

/// What the person said, as Codex takes it in: the words, the paths of
/// the files sent with them, the pictures as pictures, and each skill
/// named (`$name`) as that skill.
fn user_input(text: &str, attachments: &[Attachment], skills: &[Skill]) -> Value {
    let mut words = text.to_string();
    for file in attachments.iter().filter(|file| !file.image) {
        if let Some(path) = &file.path {
            if !words.is_empty() {
                words.push('\n');
            }
            words.push_str(path);
        }
    }
    let mut input = vec![json!({ "type": "text", "text": words, "text_elements": [] })];
    for picture in attachments.iter().filter(|file| file.image) {
        if let Some(path) = &picture.path {
            input.push(json!({ "type": "localImage", "path": path }));
        }
    }
    for skill in skills.iter().filter(|skill| names_skill(text, &skill.name)) {
        input.push(json!({ "type": "skill", "name": skill.name, "path": skill.path }));
    }
    Value::Array(input)
}

/// Whether `text` names the skill as a word of its own: `$name`, not
/// followed by more of a name.
fn names_skill(text: &str, name: &str) -> bool {
    super::names_with(text, '$', name)
}

/// The model a thread talks to and how hard it thinks, as Codex reports
/// them: on joining (`model`, `reasoningEffort`) and on a change
/// (`threadSettings`: `model`, `effort`).
fn settings_of(chat: &mut Chat, settings: &Value) {
    if let Some(model) = settings["model"].as_str().filter(|m| !m.is_empty()) {
        chat.model = Some(model.to_string());
        chat.effort = settings["reasoningEffort"]
            .as_str()
            .or(settings["effort"].as_str())
            .map(str::to_string);
    }
}

/// The models `model/list` offers, those hidden from its own picker
/// left out.
fn models_of(listed: &Value) -> Vec<ModelChoice> {
    listed["data"]
        .as_array()
        .or(listed["models"].as_array())
        .into_iter()
        .flatten()
        .filter(|model| !model["hidden"].as_bool().unwrap_or(false))
        .filter_map(|model| {
            let id = model["model"].as_str().or(model["id"].as_str())?.to_string();
            Some(ModelChoice {
                name: model["displayName"].as_str().unwrap_or(&id).to_string(),
                description: model["description"].as_str().unwrap_or_default().trim().to_string(),
                efforts: model["supportedReasoningEfforts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|option| option["reasoningEffort"].as_str().map(str::to_string))
                    .collect(),
                id,
            })
        })
        .collect()
}

/// `bash -lc 'cargo test'` as `cargo test`: the shell Codex wraps each
/// command in says nothing.
fn display_command(command: &str) -> String {
    let command = command.trim();
    for shell in ["/bin/bash", "/bin/zsh", "/bin/sh", "bash", "zsh", "sh", "/usr/bin/bash", "/usr/bin/zsh"] {
        for flags in [" -lc ", " -c "] {
            if let Some(rest) = command.strip_prefix(&format!("{shell}{flags}")) {
                let rest = rest.trim();
                if rest.len() >= 2 && rest.starts_with('\'') && rest.ends_with('\'') && !rest[1..rest.len() - 1].contains('\'') {
                    return rest[1..rest.len() - 1].to_string();
                }
                if rest.len() >= 2 && rest.starts_with('"') && rest.ends_with('"') && one_word(&rest[1..rest.len() - 1]) {
                    return unquote_double(&rest[1..rest.len() - 1]);
                }
                return rest.to_string();
            }
        }
    }
    command.to_string()
}

/// The inside of a shell's double quotes, as the shell reads it: a
/// backslash keeps only `\`, `"`, `$` and `` ` `` from their meaning.
fn unquote_double(quoted: &str) -> String {
    let mut out = String::with_capacity(quoted.len());
    let mut chars = quoted.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(&next) = chars.peek() {
                if matches!(next, '\\' | '"' | '$' | '`') {
                    out.push(next);
                    chars.next();
                    continue;
                }
            }
        }
        out.push(c);
    }
    out
}

/// Whether the inside of double quotes is all one quoted word: no quote
/// in it ends the quoting (`"a" && "b"` is two), nor is the last quote
/// taken from its meaning by a backslash.
fn one_word(quoted: &str) -> bool {
    let mut chars = quoted.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if chars.next().is_none() {
                    return false;
                }
            }
            '"' => return false,
            _ => {}
        }
    }
    true
}

/// The start of `text`, and a word that it goes on when cut.
fn cut(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    format!("{}\n…", head(text, max))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_go_by_path_and_pictures_as_pictures() {
        let input = user_input(
            "look",
            &[
                Attachment {
                    name: "a.pdf".into(),
                    image: false,
                    path: Some("/u/ThinkTerm_Uploads/a.pdf".into()),
                    thumb: None,
                },
                Attachment {
                    name: "b.png".into(),
                    image: true,
                    path: Some("/u/ThinkTerm_Uploads/b.png".into()),
                    thumb: None,
                },
            ],
            &[],
        );
        assert_eq!(
            input,
            json!([
                { "type": "text", "text": "look\n/u/ThinkTerm_Uploads/a.pdf", "text_elements": [] },
                { "type": "localImage", "path": "/u/ThinkTerm_Uploads/b.png" }
            ])
        );
    }

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Sink {
        fn texts(&self) -> Vec<String> {
            String::from_utf8(self.0.lock().unwrap().clone())
                .unwrap()
                .lines()
                .filter_map(|line| match serde_json::from_str::<Ev>(line).unwrap() {
                    Ev::Item { item: Item::Text { text, .. }, .. } => Some(text),
                    _ => None,
                })
                .collect()
        }
    }

    fn working_chat() -> Chat {
        Chat {
            thread: "t".into(),
            joined: true,
            turn: None,
            state: AgentState::Working,
            older: None,
            asks: HashMap::new(),
            edits: HashMap::new(),
            pending: HashMap::new(),
            model: None,
            effort: None,
            models: Vec::new(),
            next: None,
            held: Vec::new(),
            skills: Vec::new(),
            cwd: None,
            writing: None,
            rollout: Rollout::new(None),
            worked: Vec::new(),
            times: Vec::new(),
            last_item: None,
        }
    }

    #[test]
    fn a_thread_rename_only_sends_the_title() {
        let (_dir, mut daemon) = fake_daemon(|_, _| None);
        let mut chat = working_chat();
        for title in [Some("Fix login"), None] {
            let sink = Sink::default();
            let out = Out::new(Box::new(sink.clone()));
            let message = json!({
                "method": "thread/name/updated",
                "params": { "threadId": "t", "threadName": title }
            });
            assert!(handle_message(&mut daemon, &mut chat, &out, message).unwrap());
            let event: Ev = serde_json::from_slice(&sink.0.lock().unwrap()).unwrap();
            assert_eq!(event, Ev::Title { title: title.map(str::to_string) });
        }
    }

    fn assert_closed_for_current_and_legacy_phones(sink: &Sink) {
        let events = serde_json::Deserializer::from_slice(&sink.0.lock().unwrap())
            .into_iter::<Ev>()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert!(matches!(events.as_slice(), [
            Ev::Conversation { id },
            Ev::Error { need: Some(Need::CodexThread), can_load: false, .. }
        ] if id.is_empty()));
    }

    #[test]
    fn closing_the_attached_thread_clears_the_binding_and_allows_a_new_open() {
        let (_dir, mut daemon) = fake_daemon(|_, _| None);
        let mut chat = working_chat();
        let sink = Sink::default();
        let out = Out::new(Box::new(sink.clone()));
        let closed = |id: &str| json!({"method":"thread/closed","params":{"threadId":id}});
        assert!(handle_message(&mut daemon, &mut chat, &out, closed("other")).unwrap());
        assert!(!handle_message(&mut daemon, &mut chat, &out, closed("t")).unwrap());
        assert_closed_for_current_and_legacy_phones(&sink);
    }

    #[test]
    fn what_is_written_goes_as_it_grows_a_few_times_a_second() {
        let sink = Sink::default();
        let out = Out::new(Box::new(sink.clone()));
        let mut chat = working_chat();
        // The first words go at once; those right after wait their turn.
        chat.wrote(&out, "m1", "Hello").unwrap();
        chat.wrote(&out, "m1", ", world").unwrap();
        assert_eq!(sink.texts(), ["Hello"]);
        let due = chat.writing_due().expect("more is owed");
        assert!(due <= WRITING_EVERY);
        chat.send_writing(&out).unwrap();
        assert_eq!(sink.texts(), ["Hello", "Hello, world"]);
        assert_eq!(chat.writing_due(), None, "nothing owed once sent");
        // Another item starts afresh.
        chat.wrote(&out, "m2", "Next").unwrap();
        assert_eq!(sink.texts().last().map(String::as_str), Some("Next"));
    }

    #[test]
    fn a_turn_says_how_long_it_worked() {
        let turn = json!({ "id": "t1", "status": "completed", "durationMs": 12_400 });
        assert_eq!(worked_of(&turn), Some(("t1-worked".into(), 12)));
        let timed = json!({ "id": "t2", "startedAt": 100, "completedAt": 165 });
        assert_eq!(worked_of(&timed).map(|(_, s)| s), Some(65));
        assert_eq!(worked_of(&json!({ "id": "t3", "status": "inProgress" })), None);
        // Said after the turn's last item, as a line of its own.
        let listed = json!({ "data": [{ "id": "t1", "status": "completed", "durationMs": 9_000,
            "items": [{ "type": "agentMessage", "id": "m1", "text": "done" }] }] });
        let turns = turns_to_items(&listed);
        assert!(turns.items.iter().all(|item| !matches!(item, Item::Note { .. })));
        assert_eq!(
            turns.worked,
            [Ev::Worked {
                id: "t1-worked".into(),
                after: "m1".into(),
                seconds: 9,
                speed: None,
            }]
        );
    }

    #[test]
    fn a_skill_named_goes_as_that_skill() {
        let listed = json!({ "data": [
            { "cwd": "/w", "skills": [
                { "name": "review", "description": "Review  code\nwell", "path": "/s/review/SKILL.md", "enabled": true, "scope": "user" },
                { "name": "off", "description": "", "path": "/s/off/SKILL.md", "enabled": false, "scope": "user" },
                { "name": "review-pr", "shortDescription": "PRs", "description": "long", "path": "/s/pr/SKILL.md", "enabled": true, "scope": "repo" }
            ], "errors": [] },
            { "cwd": "/w2", "skills": [
                { "name": "review", "description": "again", "path": "/s2/review/SKILL.md", "enabled": true, "scope": "user" }
            ], "errors": [] }
        ]});
        let skills = skills_of(&listed);
        assert_eq!(skills.iter().map(|s| (s.name.as_str(), s.description.as_str())).collect::<Vec<_>>(), [("review", "Review code well"), ("review-pr", "PRs")]);
        let input = user_input("please $review-pr now", &[], &skills);
        assert_eq!(input[1], json!({ "type": "skill", "name": "review-pr", "path": "/s/pr/SKILL.md" }));
        assert_eq!(input.as_array().unwrap().len(), 2, "$review-pr is not $review");
        assert!(names_skill("$review", "review") && names_skill("go ($review)", "review"));
        assert!(!names_skill("a$review", "review") && !names_skill("$reviewer", "review"));
    }

    #[test]
    fn what_a_page_leaves_out_comes_before_older_turns() {
        let mut chat = Chat {
            thread: "t".into(),
            joined: true,
            turn: None,
            state: AgentState::Idle,
            older: None,
            asks: HashMap::new(),
            edits: HashMap::new(),
            pending: HashMap::new(),
            model: None,
            effort: None,
            models: Vec::new(),
            next: None,
            held: Vec::new(),
            skills: Vec::new(),
            cwd: None,
            writing: None,
            rollout: Rollout::new(None),
            worked: Vec::new(),
            times: Vec::new(),
            last_item: None,
        };
        let big = |n: usize| Item::Text {
            id: n.to_string(),
            text: "x".repeat(1 << 20),
        };
        let ids = |items: &[Item]| items.iter().map(|i| i.id().to_string()).collect::<Vec<_>>();
        let (page, more) = chat.page((0..6).map(big).collect());
        assert_eq!(ids(&page), ["3", "4", "5"]);
        assert!(more, "the rest is held");
        let held = std::mem::take(&mut chat.held);
        let (page, more) = chat.page(held);
        assert_eq!(ids(&page), ["0", "1", "2"]);
        assert!(!more, "nothing older");
    }

    #[test]
    fn models_and_settings_are_read_as_codex_gives_them() {
        let listed = json!({ "data": [
            { "id": "m1", "model": "gpt-5.5", "displayName": "GPT-5.5", "hidden": false,
              "supportedReasoningEfforts": [{ "reasoningEffort": "low", "description": "" }, { "reasoningEffort": "high", "description": "" }] },
            { "id": "m2", "model": "old", "displayName": "Old", "hidden": true, "supportedReasoningEfforts": [] }
        ]});
        let models = models_of(&listed);
        assert_eq!(models.len(), 1);
        assert_eq!((models[0].id.as_str(), models[0].name.as_str()), ("gpt-5.5", "GPT-5.5"));
        assert_eq!(models[0].efforts, ["low", "high"]);

        let mut chat = Chat {
            thread: "t".into(),
            joined: true,
            turn: None,
            state: AgentState::Idle,
            older: None,
            asks: HashMap::new(),
            edits: HashMap::new(),
            pending: HashMap::new(),
            model: None,
            effort: None,
            models,
            next: None,
            held: Vec::new(),
            skills: Vec::new(),
            cwd: None,
            writing: None,
            rollout: Rollout::new(None),
            worked: Vec::new(),
            times: Vec::new(),
            last_item: None,
        };
        settings_of(&mut chat, &json!({ "model": "gpt-5.5", "reasoningEffort": "high" }));
        assert_eq!((chat.model.as_deref(), chat.effort.as_deref()), (Some("gpt-5.5"), Some("high")));
        settings_of(&mut chat, &json!({ "model": "gpt-5.5", "effort": "low" }));
        assert_eq!(chat.effort.as_deref(), Some("low"));
    }

    #[test]
    fn the_shell_codex_wraps_commands_in_is_taken_off() {
        assert_eq!(display_command("/bin/bash -lc 'touch a.txt'"), "touch a.txt");
        assert_eq!(display_command("bash -c \"echo \\\"hi\\\"\""), "echo \"hi\"");
        // Codex double-quotes a command with single quotes in it.
        assert_eq!(
            display_command(r#"/bin/bash -lc "printf 'one\\ntwo\\n'; echo \$HOME \`x\`""#),
            r#"printf 'one\ntwo\n'; echo $HOME `x`"#
        );
        assert_eq!(display_command("/bin/bash -lc 'a' && 'b'"), "'a' && 'b'");
        assert_eq!(display_command(r#"/bin/bash -lc "a" && "b""#), r#""a" && "b""#);
        assert_eq!(display_command(r#"/bin/bash -lc "a\""#), r#""a\""#);
        assert_eq!(display_command("cargo test"), "cargo test");
    }

    #[test]
    fn items_of_every_kind_become_chat_items() {
        let user = json!({"type":"userMessage","id":"u","content":[{"type":"text","text":"hi"}]});
        assert_eq!(
            to_item(&user),
            Some(Item::User {
                id: "u".into(),
                text: "hi".into(),
                attachments: vec![]
            })
        );
        let empty = json!({"type":"agentMessage","id":"a","text":""});
        assert_eq!(to_item(&empty), None);
        let reasoning = json!({"type":"reasoning","id":"r","summary":["**Looking**"],"content":[]});
        assert!(matches!(to_item(&reasoning), Some(Item::Thinking { text, .. }) if text == "**Looking**"));
        let failed = json!({"type":"commandExecution","id":"c","command":"/bin/bash -lc 'false'",
            "status":"completed","exitCode":1,"commandActions":[],"cwd":"/"});
        assert!(matches!(to_item(&failed), Some(Item::Command { status: Status::Failed, exit: Some(1), .. })));
        let read = json!({"type":"commandExecution","id":"c2","command":"sed -n 1,20p a.rs",
            "status":"completed","exitCode":0,"cwd":"/",
            "commandActions":[{"type":"read","command":"sed","name":"a.rs","path":"/x/a.rs"}]});
        assert!(matches!(to_item(&read), Some(Item::Command { looks, .. }) if looks.len() == 1 && looks[0].target == "a.rs"));
        let edit = json!({"type":"fileChange","id":"e","status":"completed","changes":[
            {"path":"a.rs","kind":{"type":"update"},"diff":"--- a\n+++ b\n@@ -1 +1,2 @@\n-x\n+y\n+z\n"}]});
        assert!(matches!(to_item(&edit), Some(Item::Edit { files, .. }) if files[0].added == 2 && files[0].removed == 1));
        // A new file and a deleted one are told by what is in them; one too
        // long to be told whole says so.
        let long = "x".repeat(DIFF_KEPT);
        let edit = json!({"type":"fileChange","id":"e","status":"inProgress","changes":[
            {"path":"new.md","kind":{"type":"add"},"diff":"- one\n\n@@ two\n"},
            {"path":"old.md","kind":{"type":"delete"},"diff":"+ one\n"},
            {"path":"empty","kind":{"type":"add"},"diff":""},
            {"path":"long","kind":{"type":"add"},"diff":long}]});
        let Some(Item::Edit { files, .. }) = to_item(&edit) else {
            panic!("not an edit");
        };
        let told: Vec<_> = files
            .iter()
            .map(|file| (file.diff.as_str(), file.added, file.removed))
            .collect();
        let cut = format!("@@\n+{}\n…", &long[4..]);
        assert_eq!(
            told,
            [
                ("@@\n+- one\n+\n+@@ two", 3, 0),
                ("@@\n-+ one", 0, 1),
                ("@@", 0, 0),
                (cut.as_str(), 1, 0)
            ]
        );
        let other = json!({"type":"somethingNew","id":"n"});
        assert_eq!(to_item(&other), None);
    }

    #[test]
    fn history_is_oldest_first_with_how_turns_ended() {
        let listed = json!({
            "data": [
                {"id":"t2","status":"interrupted","items":[{"type":"userMessage","id":"u2","content":[{"type":"text","text":"second"}]}]},
                {"id":"t1","status":"completed","items":[{"type":"userMessage","id":"u1","content":[{"type":"text","text":"first"}]}]}
            ],
            "nextCursor": "c"
        });
        let turns = turns_to_items(&listed);
        let ids: Vec<_> = turns.items.iter().map(Item::id).collect();
        assert_eq!(ids, ["u1", "u2", "t2-end"]);
        assert_eq!(turns.older, Some(json!("c")));
        assert_eq!(turns.running, None);
        let running = json!({"data": [{"id":"t3","status":"inProgress","items":[]}]});
        assert_eq!(turns_to_items(&running).running.as_deref(), Some("t3"));
    }

    #[test]
    fn a_ui_server_on_this_machine_gives_its_port() {
        assert_eq!(local_port("http://127.0.0.1:34991"), Some(34991));
        assert_eq!(local_port("http://localhost:8080/"), Some(8080));
        assert_eq!(local_port("http://[::1]:5000"), Some(5000));
        assert_eq!(local_port("http://10.0.0.2:5000"), None);
        assert_eq!(local_port("http://127.0.0.1"), None);
        assert_eq!(local_port("unix:///tmp/ui.sock"), None);
    }

    #[test]
    fn a_thread_is_the_panes_when_its_ui_listens_on_a_port_of_the_panes() {
        let listed = |name: &str, origin: &str| json!({"data": [{"name": name, "httpOrigin": origin}]});
        let ports = [(34991, 42)];
        assert_eq!(owner_of(Some(&listed(UI_SERVER, "http://127.0.0.1:34991")), &ports), Owner::Pane(42));
        assert_eq!(owner_of(Some(&listed(UI_SERVER, "http://127.0.0.1:34209")), &ports), Owner::Other);
        // Another server on the port says nothing of whose the thread is.
        assert_eq!(owner_of(Some(&listed("blender", "http://127.0.0.1:34991")), &ports), Owner::Unknown);
        assert_eq!(owner_of(Some(&json!({"data": []})), &ports), Owner::Unknown);
        assert_eq!(owner_of(None, &ports), Owner::Unknown);
    }

    fn thread_in(cwd: &Path, id: &str, updated: i64, status: &str) -> Value {
        json!({"id": id, "cwd": cwd, "updatedAt": updated, "status": {"type": status}})
    }

    #[test]
    #[cfg(any(windows, target_os = "linux"))]
    fn a_portless_pane_uses_its_process_folder_before_selecting_a_thread() {
        let mut proc = super::super::PaneProc::default();
        proc.pid = std::process::id();
        let other = tempfile::tempdir().unwrap();
        let here = std::env::current_dir().unwrap();
        let threads = vec![thread_in(&here, "mine", 1, "idle"), thread_in(other.path(), "other", 2, "active")];
        let cwd = pane_folder(std::slice::from_ref(&proc)).unwrap();
        let matches = candidates(threads.clone(), &[], Some(&cwd));
        assert_eq!(matches[0].id, "mine");
        assert!(Selection::new(&matches).question.is_some());
        assert!(pane_folder(&[proc.clone(), proc]).is_none());
        assert!(pane_folder(&[]).is_none());
        assert!(candidates(threads.clone(), &[], None).is_empty());
        assert_eq!(candidates(threads, &[Owner::Pane(42)], None)[0].id, "mine");
    }

    #[test]
    fn only_a_unique_ui_match_is_automatic() {
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path();
        for other in [Owner::Other, Owner::Unknown] {
            let mine = if other == Owner::Other { here } else { Path::new("/elsewhere") };
            let threads = vec![thread_in(mine, "mine", 1, "idle"), thread_in(here, "other", 2, "active")];
            let found = candidates(threads, &[Owner::Pane(42), other], Some(here));
            assert_eq!(found.len(), 1);
            assert_eq!(found[0].id, "mine");
            assert!(Selection::new(&found).question.is_none());
        }
        // /resume can leave both the old conversation and a newer blank
        // one on the same port. A running turn does not break the tie.
        for state in ["idle", "active"] {
            let threads = vec![thread_in(here, "history", 1, "idle"), thread_in(here, "new", 3, state)];
            for owners in [&[Owner::Pane(42), Owner::Pane(42)][..], &[]] {
                let found = candidates(threads.clone(), owners, Some(here));
                assert_eq!(found.len(), 2);
                assert!(Selection::new(&found).question.is_some());
            }
        }
    }

    #[test]
    fn a_folder_alone_needs_confirmation_and_never_takes_another_terminals_thread() {
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path();
        let two = vec![thread_in(here, "a", 1, "idle"), thread_in(here, "b", 2, "idle")];
        assert!(candidates(two.clone(), &[], None).is_empty());
        assert!(candidates(two.clone(), &[Owner::Other, Owner::Other], Some(here)).is_empty());
        assert!(candidates(vec![thread_in(Path::new("/elsewhere"), "x", 1, "idle")], &[], Some(here)).is_empty());
        let found = candidates(two, &[Owner::Unknown, Owner::Other], Some(here));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "a");
        assert!(Selection::new(&found).question.is_some());
    }

    /// A daemon of the test's on a Unix socket: each request is answered
    /// with what `answer` gives for its method and params, or not at all.
    fn fake_daemon(answer: impl Fn(&str, &Value) -> Option<Value> + Send + 'static) -> (tempfile::TempDir, Daemon) {
        fake_daemon_rpc(move |method, params| answer(method, params).map(Ok))
    }

    fn fake_daemon_rpc(
        answer: impl Fn(&str, &Value) -> Option<Result<Value, &'static str>> + Send + 'static,
    ) -> (tempfile::TempDir, Daemon) {
        use std::io::{Read, Write};
        #[cfg(unix)]
        use std::os::unix::net::UnixListener;
        #[cfg(windows)]
        use uds_windows::UnixListener;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.sock");
        let listener = UnixListener::bind(&path).unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut head = Vec::new();
            let mut byte = [0u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).unwrap();
                head.push(byte[0]);
            }
            stream
                .write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n")
                .unwrap();
            loop {
                let mut start = [0u8; 2];
                if stream.read_exact(&mut start).is_err() {
                    return;
                }
                let len = match start[1] & 0x7F {
                    126 => {
                        let mut len = [0u8; 2];
                        stream.read_exact(&mut len).unwrap();
                        u16::from_be_bytes(len) as usize
                    }
                    127 => {
                        let mut len = [0u8; 8];
                        stream.read_exact(&mut len).unwrap();
                        u64::from_be_bytes(len) as usize
                    }
                    len => len as usize,
                };
                let mut mask = [0u8; 4];
                stream.read_exact(&mut mask).unwrap();
                let mut payload = vec![0u8; len];
                stream.read_exact(&mut payload).unwrap();
                payload.iter_mut().enumerate().for_each(|(i, b)| *b ^= mask[i % 4]);
                if start[0] & 0x0F == 0x8 {
                    return;
                }
                let message: Value = serde_json::from_slice(&payload).unwrap();
                let (Some(id), Some(method)) = (message.get("id"), message["method"].as_str()) else {
                    continue;
                };
                let Some(result) = answer(method, &message["params"]) else {
                    continue;
                };
                let text = match result {
                    Ok(result) => json!({ "id": id, "result": result }),
                    Err(message) => json!({ "id": id, "error": { "message": message } }),
                }.to_string();
                let mut frame = vec![0x81];
                if text.len() < 126 {
                    frame.push(text.len() as u8);
                } else {
                    frame.push(126);
                    frame.extend_from_slice(&(text.len() as u16).to_be_bytes());
                }
                frame.extend_from_slice(text.as_bytes());
                stream.write_all(&frame).unwrap();
            }
        });
        let (mut reader, writer) = ws::connect(&path).unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            while let Ok(ws::Message::Text(text)) = reader.next() {
                if tx.send(Input::Agent(serde_json::from_str(&text).unwrap())).is_err() {
                    return;
                }
            }
        });
        let daemon = Daemon {
            writer: Arc::new(Mutex::new(writer)),
            rx,
            later: VecDeque::new(),
            next_id: 0,
        };
        (dir, daemon)
    }

    #[test]
    fn a_failed_resume_is_not_a_blank_chat_when_there_was_history() {
        for preview in ["previous turn", ""] {
            let (_dir, mut daemon) = fake_daemon_rpc(move |method, _| {
                Some(match method {
                    "thread/loaded/list" => Ok(json!({ "data": ["t"] })),
                    "thread/read" => Ok(json!({ "thread": { "id": "t", "preview": preview } })),
                    "mcpServerStatus/list" => Ok(json!({ "data": [{ "name": UI_SERVER, "httpOrigin": "http://localhost:4001" }] })),
                    "thread/resume" => Err("not available"),
                    _ => Ok(json!({})),
                })
            });
            let sink = Sink::default();
            let out = Out::new(Box::new(sink.clone()));
            daemon.later.push_back(Input::ClientGone);
            open_chat(&mut daemon, &mut Target::default(), &out, None, || Some(vec![(4001, std::process::id())])).unwrap();
            let events = serde_json::Deserializer::from_slice(&sink.0.lock().unwrap())
                .into_iter::<Ev>().collect::<Result<Vec<_>, _>>().unwrap();
            if preview.is_empty() {
                assert!(matches!(events[2], Ev::History { reset: true, .. }));
            } else {
                assert!(matches!(events.as_slice(), [Ev::Conversation { .. }, Ev::Error { need: Some(Need::CodexThread), .. }]));
            }
        }
    }

    #[test]
    fn leaving_the_picker_neither_joins_nor_sends_and_folder_matches_have_no_preview() {
        let folder = tempfile::tempdir().unwrap();
        let here = folder.path().to_owned();
        let (sent, received) = mpsc::channel();
        let (_dir, mut daemon) = fake_daemon(move |method, params| {
            Some(match method {
                "thread/loaded/list" => json!({ "data": ["one", "two"] }),
                "thread/read" => json!({ "thread": {
                    "id": params["threadId"], "cwd": here, "name": "title", "preview": "private",
                }}),
                "mcpServerStatus/list" => json!({ "data": [] }),
                "barrier" => json!({}),
                _ => {
                    sent.send(method.to_owned()).unwrap();
                    json!({})
                }
            })
        });
        let mut target = Target { cwd: Some(folder.path().to_owned()), ..Target::default() };
        let sink = Sink::default();
        let out = Out::new(Box::new(sink.clone()));
        daemon.later.push_back(Input::Op(Op::Send {
            text: "early".into(), attachments: vec![], client_id: None, binding: None,
        }));
        daemon.later.push_back(Input::ClientGone);
        open_chat(&mut daemon, &mut target, &out, None, || Some(vec![(4001, 42)])).unwrap();
        daemon.call("barrier", json!({})).unwrap();
        assert!(received.try_recv().is_err());
        let events = serde_json::Deserializer::from_slice(&sink.0.lock().unwrap())
            .into_iter::<Ev>().collect::<Result<Vec<_>, _>>().unwrap();
        assert!(matches!(events.as_slice(), [Ev::Ask { ask }, Ev::Refused { .. }]
            if ask.questions[0].options.len() == 2 && ask.questions[0].options.iter().all(|o| o.description.is_empty())));
    }

    #[test]
    fn a_legacy_question_answer_cannot_authorize_a_codex_pick() {
        let (_dir, mut daemon) = fake_daemon(|_, _| None);
        let threads = candidates(vec![json!({"id":"a"}), json!({"id":"b"})], &[Owner::Pane(42); 2], None);
        let question = Selection::new(&threads).question.unwrap();
        let sink = Sink::default();
        let out = Out::new(Box::new(sink.clone()));
        // An older phone echoes the question and can rebind its outbox to b.
        daemon.later.extend([
            Input::Op(Op::Answer {
                ask: question.clone(), choice: Choice::Accept, answers: vec!["b".into()], selections: vec![vec!["b".into()]],
            }),
            Input::Op(Op::Send {
                text: "early".into(), attachments: vec![], client_id: None, binding: Some("codex:b".into()),
            }),
            Input::ClientGone,
        ]);
        assert!(choose(&mut daemon, &out, &question, &threads).unwrap().is_none());
        let events = serde_json::Deserializer::from_slice(&sink.0.lock().unwrap())
            .into_iter::<Ev>().collect::<Result<Vec<_>, _>>().unwrap();
        assert!(matches!(events.as_slice(), [Ev::Ask { .. }, Ev::Error { need: Some(Need::CodexThread), .. }]));
    }

    #[test]
    fn same_ui_threads_wait_for_a_valid_pick_and_only_write_to_that_id() {
        let (sent, received) = mpsc::channel();
        let (_dir, mut daemon) = fake_daemon(move |method, params| {
            let id = params["threadId"].as_str().unwrap_or_default();
            Some(match method {
                "thread/loaded/list" => json!({ "data": ["new", "history"] }),
                "thread/read" => json!({ "thread": {
                    "id": id, "name": "same title", "updatedAt": if id == "new" { 2 } else { 1 },
                    "status": { "type": "idle" },
                }}),
                "mcpServerStatus/list" => json!({ "data": [{ "name": UI_SERVER, "httpOrigin": "http://localhost:4001" }] }),
                "thread/resume" | "thread/turns/list" | "turn/start" => {
                    sent.send((method.to_owned(), id.to_owned())).unwrap();
                    json!({ "thread": { "id": id }, "data": [] })
                }
                _ => json!({}),
            })
        });
        let sink = Sink::default();
        let out = Out::new(Box::new(sink.clone()));
        let ports = || Some(vec![(4001, std::process::id())]);
        let target = Target::default();
        let threads = find_threads(&mut daemon, None, &ports().unwrap()).unwrap();
        let selection = Selection::new(&threads);
        let question = selection.question.as_deref().unwrap();
        let send = |id: Option<&str>| Input::Op(Op::Send {
            text: "hello".into(), attachments: vec![], client_id: None, binding: id.map(str::to_owned),
        });
        let answer = |ask: &str, id: &str| Input::Op(Op::PickCodex { ask: ask.into(), thread: id.into() });
        daemon.later.extend([
            send(None), answer("stale", "new"), answer(question, "other"), answer(question, "history"),
            send(None), send(Some("codex:new")), send(Some("codex:history")), Input::ClientGone,
        ]);
        let id = choose(&mut daemon, &out, question, &threads).unwrap().unwrap();
        assert_eq!(id, "history");
        let events = serde_json::Deserializer::from_slice(&sink.0.lock().unwrap())
            .into_iter::<Ev>().collect::<Result<Vec<_>, _>>().unwrap();
        assert!(matches!(events.as_slice(), [Ev::Ask { ask }, Ev::Refused { .. }, Ev::Refused { .. }, Ev::Refused { .. }]
            if ask.questions[0].options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>() == ["new", "history"]));
        assert!(received.try_recv().is_err());
        let found = selection.recheck(&mut daemon, &target, ports, &id).unwrap();
        follow(&mut daemon, found, &target, &out, selection, ports).unwrap();
        daemon.call("barrier", json!({})).unwrap();
        let calls: Vec<_> = received.try_iter().collect();
        assert_eq!(calls, ["thread/resume", "thread/turns/list", "turn/start"].map(|m| (m.into(), "history".into())));
    }

    #[test]
    fn a_folder_match_cannot_receive_a_write_if_the_pane_exits_during_discovery() {
        if !SEES_PANE_PROCESSES {
            return;
        }
        let folder = tempfile::tempdir().unwrap();
        let thread = thread_in(folder.path(), "a", 1, "idle");
        let mut threads = candidates(vec![thread.clone()], &[], Some(folder.path()));
        let selection = Selection::new(&threads);
        let (exited, gone) = mpsc::channel();
        let (sent, received) = mpsc::channel();
        let (_dir, mut daemon) = fake_daemon(move |method, _| {
            Some(match method {
                "thread/loaded/list" => json!({ "data": ["a"] }),
                "thread/read" => {
                    // The shared daemon keeps the thread loaded without a close.
                    exited.send(()).unwrap();
                    json!({ "thread": thread })
                }
                "turn/start" | "turn/steer" => {
                    sent.send(()).unwrap();
                    json!({})
                }
                _ => json!({ "data": [] }),
            })
        });
        let target = Target { cwd: Some(folder.path().to_owned()), ..Target::default() };
        let sink = Sink::default();
        let out = Out::new(Box::new(sink.clone()));
        daemon.later.push_back(Input::Op(Op::Send {
            text: "early".into(), attachments: vec![], client_id: None, binding: Some("codex:a".into()),
        }));
        daemon.later.push_back(Input::ClientGone);
        follow(&mut daemon, threads.pop().unwrap(), &target, &out, selection, || {
            gone.try_recv().is_err().then(Vec::new)
        }).unwrap();
        daemon.call("barrier", json!({})).unwrap();
        assert!(received.try_recv().is_err());
        let events = serde_json::Deserializer::from_slice(&sink.0.lock().unwrap())
            .into_iter::<Ev>().collect::<Result<Vec<_>, _>>().unwrap();
        assert!(matches!(events.last(), Some(Ev::Error { need: Some(Need::CodexThread), .. })));
    }

    #[test]
    fn a_new_thread_on_the_same_port_before_a_send_stops_the_write() {
        let (sent, received) = mpsc::channel();
        let (_dir, mut daemon) = fake_daemon(move |method, params| {
            let id = &params["threadId"];
            Some(match method {
                "thread/loaded/list" => json!({ "data": ["history", "new"] }),
                "thread/read" => json!({ "thread": { "id": id } }),
                "mcpServerStatus/list" => json!({ "data": [{ "name": UI_SERVER, "httpOrigin": "http://localhost:4001" }] }),
                "turn/start" | "turn/steer" => {
                    sent.send(()).unwrap();
                    json!({})
                }
                _ => json!({ "data": [] }),
            })
        });
        let sink = Sink::default();
        let out = Out::new(Box::new(sink.clone()));
        let pid = std::process::id();
        let mut threads = candidates(vec![json!({"id":"history"})], &[Owner::Pane(pid)], None);
        let selection = Selection::new(&threads);
        daemon.later.push_back(Input::Op(Op::Send {
            text: "hello".into(), attachments: vec![], client_id: None, binding: Some("codex:history".into()),
        }));
        daemon.later.push_back(Input::ClientGone);
        follow(&mut daemon, threads.pop().unwrap(), &Target::default(), &out, selection, || Some(vec![(4001, pid)])).unwrap();
        daemon.call("barrier", json!({})).unwrap();
        assert!(received.try_recv().is_err());
        let events = serde_json::Deserializer::from_slice(&sink.0.lock().unwrap())
            .into_iter::<Ev>().collect::<Result<Vec<_>, _>>().unwrap();
        assert!(matches!(events.last(), Some(Ev::Error { need: Some(Need::CodexThread), .. })));
    }

    #[test]
    fn a_partial_listing_does_not_make_a_thread_unique() {
        let (_dir, mut daemon) = fake_daemon(|method, params| {
            Some(match method {
                "thread/loaded/list" => json!({ "data": ["a", "b"] }),
                "thread/read" if params["threadId"] == "a" => json!({ "thread": { "id": "a" } }),
                _ => json!({}),
            })
        });
        assert!(find_threads(&mut daemon, None, &[(4001, 42)]).is_err());
    }

    #[test]
    fn the_pane_s_thread_is_found_by_the_port_its_ui_serves_it_on() {
        let folder = tempfile::tempdir().unwrap();
        let here = folder.path().to_path_buf();
        let (_dir, mut daemon) = fake_daemon(move |method, params| {
            let id = params["threadId"].as_str().unwrap_or_default();
            match method {
                "thread/loaded/list" => Some(json!({ "data": ["mine", "other", "helper"] })),
                "thread/read" => Some(json!({ "thread": match id {
                    "mine" => thread_in(&here, "mine", 1, "idle"),
                    "other" => thread_in(&here, "other", 2, "active"),
                    // A sub-agent's.
                    _ => json!({"id": id, "cwd": here, "source": {"subAgent": {}}, "status": {"type": "active"}}),
                }})),
                "mcpServerStatus/list" => {
                    let port = if id == "mine" { 4001 } else { 4002 };
                    let origin = format!("http://127.0.0.1:{port}");
                    Some(json!({ "data": [{ "name": params["serverName"], "httpOrigin": origin }] }))
                }
                _ => None,
            }
        });
        let found = find_threads(&mut daemon, Some(folder.path()), &[(4001, 42)]).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].ui_pid, Some(42));
        assert_eq!(found[0].id, "mine");
        assert!(Selection::new(&found).question.is_none());
        let found = find_threads(&mut daemon, Some(folder.path()), &[]).unwrap();
        assert_eq!(found.len(), 2);
        assert!(Selection::new(&found).question.is_some());
    }

    #[test]
    fn only_a_codex_not_listening_yet_is_waited_for() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        let folder = tempfile::tempdir().unwrap();
        let here = folder.path().to_owned();
        let lists = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&lists);
        let (_dir, mut daemon) = fake_daemon(move |method, params| {
            let id = params["threadId"].as_str().unwrap_or_default();
            Some(match method {
                "thread/loaded/list" => {
                    counted.fetch_add(1, Ordering::SeqCst);
                    json!({ "data": ["other"] })
                }
                "thread/read" => json!({ "thread": thread_in(&here, id, 1, "idle") }),
                // Started by another kind of client: no UI serves it.
                "mcpServerStatus/list" => json!({ "data": [] }),
                _ => json!({}),
            })
        });
        // A Codex listening already, or none in the pane: looked for once.
        for ports in [Some(vec![(4001, 42)]), None] {
            lists.store(0, Ordering::SeqCst);
            let mut once = Some(ports);
            let found = current_threads(&mut daemon, Some(folder.path()), || once.take().flatten()).unwrap();
            assert!(Selection::new(&found).question.is_some());
            let found = &found[0];
            assert_eq!((found.id.as_str(), found.ui_pid), ("other", None));
            assert_eq!(lists.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn a_starting_ui_replaces_the_old_thread_in_the_same_folder() {
        let folder = tempfile::tempdir().unwrap();
        let here = folder.path().to_owned();
        let (_dir, mut daemon) = fake_daemon(move |method, params| {
            let id = params["threadId"].as_str().unwrap_or_default();
            Some(match method {
                "thread/loaded/list" => json!({ "data": ["old", "new"] }),
                "thread/read" => json!({ "thread": if id == "old" {
                    thread_in(&here, id, 2, "active")
                } else {
                    thread_in(&here, id, 1, "idle")
                }}),
                "mcpServerStatus/list" => {
                    let port = if id == "old" { 4001 } else { 4002 };
                    json!({ "data": [{ "name": UI_SERVER, "httpOrigin": format!("http://127.0.0.1:{port}") }] })
                }
                "thread/resume" | "thread/turns/list" => {
                    assert_eq!(id, "new");
                    json!({ "data": [] })
                }
                _ => json!({}),
            })
        });
        // Before the terminal starts listening, a folder match would pick "old".
        let mut ports = [Some(vec![]), Some(vec![(4002, std::process::id())])].into_iter();
        let mut found = current_threads(&mut daemon, Some(folder.path()), || ports.next().unwrap()).unwrap();
        let selection = Selection::new(&found);
        assert!(selection.question.is_none());
        let found = found.pop().unwrap();
        assert_eq!(found.id, "new");
        let sink = Sink::default();
        daemon.later.push_back(Input::ClientGone);
        follow(&mut daemon, found, &Target::default(), &Out::new(Box::new(sink.clone())), selection, || None).unwrap();
        let events = serde_json::Deserializer::from_slice(&sink.0.lock().unwrap())
            .into_iter::<Ev>().collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(events[0], Ev::Conversation { id: "codex:new".into() });
        assert!(matches!(events[1], Ev::Hello { .. }));
        assert!(matches!(events[2], Ev::History { reset: true, .. }));
    }

    #[test]
    fn a_dead_terminal_cannot_serve_a_chat_via_the_still_running_daemon() {
        let mut child = crate::process::passing().spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        let sink = Sink::default();
        let out = Out::new(Box::new(sink.clone()));
        assert!(!ui_left(None, &out).unwrap());
        assert!(!ui_left(Some(&Watched::new(std::process::id())), &out).unwrap());
        assert!(ui_left(Some(&Watched::new(pid)), &out).unwrap());
        assert_closed_for_current_and_legacy_phones(&sink);
    }

    #[test]
    fn an_answer_not_come_in_time_is_none() {
        let (_dir, mut daemon) = fake_daemon(|method, _| (method == "fast").then(|| json!({"ok": true})));
        let answers = daemon
            .call_all(vec![("fast", json!({})), ("slow", json!({}))], Duration::from_millis(200))
            .unwrap();
        assert_eq!(answers, [Some(json!({"ok": true})), None]);
    }

    #[test]
    fn a_thread_waiting_on_a_person_is_blocked() {
        assert_eq!(state_of(&json!({"type":"active","activeFlags":["waitingOnApproval"]})), AgentState::Blocked);
        assert_eq!(state_of(&json!({"type":"active","activeFlags":[]})), AgentState::Working);
        assert_eq!(state_of(&json!({"type":"idle"})), AgentState::Idle);
    }

    #[test]
    fn questions_to_pick_from_and_permissions_are_answered_here_as_codex_takes_them() {
        let edits = HashMap::new();
        let params = json!({ "threadId": "t", "turnId": "u", "itemId": "i", "isBlocking": true, "questions": [
            { "id": "color", "header": "Color", "question": "Which color?", "isOther": true, "isSecret": false,
              "options": [{ "label": "Red", "description": "warm" }, { "label": "Blue", "description": "cool" }] },
            { "id": "size", "header": "Size", "question": "Which size?", "options": [{ "label": "S", "description": "" }] } ] });
        let (ask, answering) =
            ask_of("item/tool/requestUserInput", &json!(7), &params, &edits).unwrap();
        assert_eq!((ask.id.as_str(), ask.kind), ("7", AskKind::Question));
        assert_eq!(ask.choices, [Choice::Accept, Choice::Decline]);
        assert_eq!(
            (
                ask.questions[0].header.as_str(),
                ask.questions[0].options[1].label.as_str()
            ),
            ("Color", "Blue")
        );
        assert_eq!(
            answering,
            Answering::Questions(vec!["color".into(), "size".into()])
        );
        // Picked, as a newer client sends picks and as an older one does.
        let picked = answer_of(
            &ask,
            &answering,
            Choice::Accept,
            vec![],
            vec![vec!["Blue".into()], vec!["S".into()]],
        );
        assert_eq!(
            picked.unwrap(),
            json!({ "answers": { "color": { "answers": ["Blue"] }, "size": { "answers": ["S"] } } })
        );
        let older = answer_of(
            &ask,
            &answering,
            Choice::Accept,
            vec!["Red".into(), "S".into()],
            vec![],
        )
        .unwrap();
        assert_eq!(older["answers"]["color"], json!({ "answers": ["Red"] }));
        assert!(answer_of(
            &ask,
            &answering,
            Choice::Accept,
            vec!["Green".into(), "S".into()],
            vec![]
        )
        .is_err());
        assert!(answer_of(&ask, &answering, Choice::Accept, vec!["Red".into()], vec![]).is_err());
        assert!(answer_of(
            &ask,
            &answering,
            Choice::Accept,
            vec![],
            vec![vec!["Red".into(), "Blue".into()], vec!["S".into()]]
        )
        .is_err());
        assert!(answer_of(&ask, &answering, Choice::AcceptForSession, vec![], vec![]).is_err());
        // Declined: none answered, as Codex's terminal sends questions left so.
        let declined = answer_of(&ask, &answering, Choice::Decline, vec![], vec![]).unwrap();
        assert_eq!(
            declined,
            json!({ "answers": { "color": { "answers": [] }, "size": { "answers": [] } } })
        );

        // An answer to write, or a secret: in the terminal.
        for question in [
            json!({ "id": "why", "header": "", "question": "Why?", "options": null }),
            json!({ "id": "key", "header": "", "question": "Key?", "isSecret": true,
                "options": [{ "label": "x", "description": "" }] }),
        ] {
            let (ask, answering) = ask_of(
                "item/tool/requestUserInput",
                &json!("r"),
                &json!({ "questions": [question] }),
                &edits,
            )
            .unwrap();
            assert!(ask.choices.is_empty());
            assert_eq!(answering, Answering::Terminal);
            assert_eq!(
                answer_of(&ask, &answering, Choice::Accept, vec![], vec![]),
                Err("answer it in the terminal")
            );
        }

        // Permissions: given as asked, for the turn or the session, or none.
        // Codex says plain paths twice, in `entries` and in the older words.
        let asked = json!({ "network": { "enabled": true }, "fileSystem": { "read": null, "write": ["/w/out"],
            "entries": [
                { "path": { "type": "path", "path": "/w/out" }, "access": "write" },
                { "path": { "type": "glob_pattern", "pattern": "/w/**/*.lock" }, "access": "read" },
                { "path": { "type": "special", "value": { "kind": "project_roots", "subpath": "build" } }, "access": "write" },
                { "path": { "type": "special", "value": { "kind": "slash_tmp" } }, "access": "deny" } ] } });
        let request = json!({ "threadId": "t", "cwd": "/w", "reason": "to fetch crates", "permissions": asked });
        let (ask, answering) = ask_of(
            "item/permissions/requestApproval",
            &json!(8),
            &request,
            &edits,
        )
        .unwrap();
        assert_eq!(ask.kind, AskKind::Access);
        assert_eq!(
            ask.body,
            "network\nwrite /w/out\nread glob /w/**/*.lock\nwrite :workspace_roots/build\ndeny read /tmp"
        );
        assert_eq!(
            (ask.reason.as_deref(), ask.cwd.as_deref()),
            (Some("to fetch crates"), Some("/w"))
        );
        let given = answer_of(&ask, &answering, Choice::AcceptForSession, vec![], vec![]).unwrap();
        assert_eq!(given, json!({ "permissions": asked, "scope": "session" }));
        let refused = answer_of(&ask, &answering, Choice::Decline, vec![], vec![]).unwrap();
        assert_eq!(refused, json!({ "permissions": {}, "scope": "turn" }));
        // From a Codex that has only the older words.
        let older = json!({ "fileSystem": { "read": ["/w/a"], "write": ["/w/b"] } });
        assert_eq!(permissions_asked(&older), "read /w/a\nwrite /w/b");
        let unknown = json!({ "kind": "unknown", "path": ":cache", "subpath": "pip" });
        assert_eq!(special_path(&unknown), ":cache/pip");

        // An MCP server's own form: what it asks, named by the server,
        // answered in the terminal.
        let form = json!({ "threadId": "t", "serverName": "docs", "mode": "form", "message": "Sign in to go on" });
        let (ask, answering) =
            ask_of("mcpServer/elicitation/request", &json!(9), &form, &edits).unwrap();
        assert_eq!(
            (ask.kind, ask.choices.is_empty(), answering),
            (AskKind::Question, true, Answering::Terminal)
        );
        let question = &ask.questions[..];
        assert_eq!(question.len(), 1);
        assert_eq!(question[0].question, "docs: Sign in to go on");
        assert!(question[0].options.is_empty());

        // A command's approval, as before.
        let (ask, answering) = ask_of(
            "item/commandExecution/requestApproval",
            &json!(10),
            &json!({ "command": "ls", "cwd": "/w" }),
            &edits,
        )
        .unwrap();
        let decided =
            answer_of(&ask, &answering, Choice::AcceptForSession, vec![], vec![]).unwrap();
        assert_eq!(decided, json!({ "decision": "acceptForSession" }));
        assert!(ask_of("item/unknown", &json!(11), &json!({}), &edits).is_none());
    }

    #[test]
    fn explicit_command_decisions_limit_both_the_card_and_the_reply() {
        let command = |offered: Value| {
            ask_of(
                "item/commandExecution/requestApproval",
                &json!(1),
                &json!({"kind":"command","command":"pwd","availableDecisions":offered}),
                &HashMap::new(),
            ).unwrap()
        };
        for (offered, choices, negative) in [
            (json!(["accept", "cancel"]), vec![Choice::Accept, Choice::Decline], "cancel"),
            (json!(["decline", "accept", "accept"]), vec![Choice::Decline, Choice::Accept], "decline"),
            (json!(["cancel", "decline"]), vec![Choice::Decline], "decline"),
            (json!(["acceptForSession"]), vec![Choice::AcceptForSession], ""),
            (json!([]), vec![], ""),
            (json!(["unknown", {"acceptWithExecpolicyAmendment": {}}]), vec![], ""),
            (json!("accept"), vec![], ""),
        ] {
            let (ask, answering) = command(offered.clone());
            assert_eq!(ask.choices, choices, "{offered}");
            for (choice, reply) in [
                (Choice::Accept, "accept"),
                (Choice::AcceptForSession, "acceptForSession"),
                (Choice::Decline, negative),
            ] {
                let result = answer_of(&ask, &answering, choice, vec![], vec![]);
                if choices.contains(&choice) {
                    assert_eq!(result.unwrap(), json!({"decision": reply}), "{offered}");
                } else {
                    assert!(result.is_err(), "{offered}");
                }
            }
        }
        assert_eq!(command(Value::Null).0.choices, [Choice::Accept, Choice::AcceptForSession, Choice::Decline]);
    }

    #[test]
    fn a_network_approval_is_readable_by_phones_before_access() {
        let mut params = json!({
            "kind": "command",
            "networkApprovalContext": { "host": "example.com", "protocol": "https" },
            "availableDecisions": ["accept", "cancel"],
        });
        let request = |params: &Value| {
            ask_of(
                "item/commandExecution/requestApproval",
                &json!(7),
                params,
                &HashMap::new(),
            )
            .unwrap()
        };
        let (ask, answering) = request(&params);
        let line = json!(Ev::Ask { ask: ask.clone() });
        // 0.7.1 ignores new fields, but drops the whole event for a new kind.
        assert_eq!(line["ask"]["kind"], "tool");
        assert_eq!(line["ask"]["network_access"], true);
        assert_eq!(line["ask"]["cancel_turn"], true);
        assert_eq!(line["ask"]["reason"], "Declining also stops the current turn.");
        assert_eq!(line["ask"]["body"], "network example.com (https)");
        assert_eq!(line["ask"]["choices"], json!(["accept", "decline"]));
        let reply = |choice| answer_of(&ask, &answering, choice, vec![], vec![]);
        assert_eq!(reply(Choice::Accept).unwrap(), json!({"decision": "accept"}));
        assert_eq!(reply(Choice::Decline).unwrap(), json!({"decision": "cancel"}));
        assert!(reply(Choice::AcceptForSession).is_err());

        params["availableDecisions"] = json!(["accept", "acceptForSession", "cancel"]);
        let (ask, answering) = request(&params);
        assert_eq!(
            answer_of(&ask, &answering, Choice::AcceptForSession, vec![], vec![]).unwrap(),
            json!({"decision": "acceptForSession"})
        );
    }

    /// Who says yes has read all that it lets Codex do. As Codex 0.180 asks.
    #[test]
    fn an_approval_says_what_it_lets_codex_do_besides() {
        let edits = HashMap::from([("i".to_string(), vec!["/w/a.rs".to_string()])]);
        let asked =
            |method: &str, params: Value| ask_of(method, &json!(1), &params, &edits).unwrap();
        let command = |params: Value| asked("item/commandExecution/requestApproval", params).0;
        let once = [Choice::Accept, Choice::Decline];
        let for_session = [Choice::Accept, Choice::AcceptForSession, Choice::Decline];

        // A plain command, of a Codex that says what it may be answered and
        // of an older one.
        let plain = json!({ "kind": "command", "command": "/bin/bash -lc 'ls /srv'", "cwd": "/w",
            "availableDecisions": ["accept", { "acceptWithExecpolicyAmendment": { "execpolicy_amendment": ["ls"] } }, "cancel"] });
        for (params, expected) in [
            (plain, once.as_slice()),
            (json!({ "command": "ls /srv", "cwd": "/w" }), for_session.as_slice()),
        ] {
            let ask = command(params);
            assert_eq!((ask.kind, ask.body.as_str()), (AskKind::Command, "ls /srv"));
            assert_eq!(ask.choices, expected);
        }

        // More than its sandbox lets it, with the command that needs it.
        let mut more = json!({ "kind": "command", "command": "/bin/bash -lc 'touch /srv/x'", "cwd": "/w",
            "reason": "to fetch crates", "availableDecisions": ["accept", "cancel"],
            "additionalPermissions": { "network": { "enabled": true }, "fileSystem": { "read": null, "write": ["/srv"],
                "entries": [{ "path": { "type": "path", "path": "/srv" }, "access": "write" }] } } });
        let ask = command(more.clone());
        assert_eq!(ask.kind, AskKind::Command);
        assert!(json!(&ask).get("network_access").is_none());
        assert_eq!(
            ask.body,
            "touch /srv/x\n\nadditional permissions:\nnetwork\nwrite /srv"
        );
        assert_eq!(ask.reason.as_deref(), Some("to fetch crates\nDeclining also stops the current turn."));
        assert_eq!(ask.choices, once);
        // That is said of a command too long to be shown whole as well.
        more["command"] = json!("x".repeat(ASK_KEPT + 1));
        let body = command(more).body;
        assert!(body.ends_with("x\n…\n\nadditional permissions:\nnetwork\nwrite /srv"));

        // A host of the network: no command comes with it.
        let ask = command(
            json!({ "kind": "command", "reason": "Network access to example.com requires approval",
            "networkApprovalContext": { "host": "example.com", "protocol": "https" },
            "availableDecisions": ["accept", "acceptForSession", "cancel"] }),
        );
        assert_eq!(
            (ask.kind, ask.body.as_str()),
            (AskKind::Tool, "network example.com (https)")
        );
        assert_eq!(ask.choices, for_session);

        // Where, if that is not here.
        let elsewhere = |id: &str| {
            command(json!({ "command": "ls /srv", "cwd": "/w", "environmentId": id })).body
        };
        assert_eq!(elsewhere("local"), "ls /srv");
        assert_eq!(elsewhere("devbox"), "ls /srv\n\nenvironment: devbox");
        let access =
            json!({ "environmentId": "devbox", "permissions": { "network": { "enabled": true } } });
        assert_eq!(
            asked("item/permissions/requestApproval", access).0.body,
            "network\n\nenvironment: devbox"
        );

        // What it types into a program that runs, each time.
        let ask = command(
            json!({ "kind": "writeStdin", "command": "write_stdin --session-id 7 'y\n'", "cwd": "/w",
            "availableDecisions": ["accept", "cancel"] }),
        );
        assert_eq!(ask.body, "write_stdin --session-id 7 'y\n'");
        assert_eq!(ask.choices, once);

        // A file it moves: where to is a file written as well. One that is
        // there is written over, by this and by a file it adds.
        let dir = tempfile::tempdir().unwrap();
        let there = dir.path().join("a.txt").display().to_string();
        std::fs::write(&there, "one\n").unwrap();
        for (change, said) in [
            (
                json!({ "path": there, "kind": { "type": "add" }, "diff": "new\n" }),
                format!("{there}\noverwrites the file"),
            ),
            (
                json!({ "path": "/w/a.rs", "kind": { "type": "update", "move_path": there }, "diff": "" }),
                format!("/w/a.rs → {there}\noverwrites the file"),
            ),
            (
                json!({ "path": there, "kind": { "type": "update", "move_path": null }, "diff": "" }),
                there.clone(),
            ),
            (
                json!({ "path": there, "kind": { "type": "delete" }, "diff": "one\n" }),
                there.clone(),
            ),
        ] {
            assert_eq!(changed_path(&change, None), Some(said));
        }
        let missing = dir.path().join("b.rs").display().to_string();
        let moved = json!({ "path": "/w/a.rs", "kind": { "type": "update", "move_path": missing }, "diff": "" });
        assert_eq!(changed_path(&moved, None), Some(format!("/w/a.rs → {missing}")));
        let kept = json!({ "path": "/w/a.rs", "kind": { "type": "update", "move_path": null }, "diff": "" });
        assert_eq!(changed_path(&kept, None).as_deref(), Some("/w/a.rs"));

        // Files: the change is in the chat, by its item.
        let change = |params: Value| asked("item/fileChange/requestApproval", params).0.body;
        assert_eq!(change(json!({ "itemId": "i" })), "/w/a.rs");
        assert_eq!(change(json!({ "itemId": "another" })), "…");
        assert_eq!(
            change(json!({ "itemId": "i", "grantRoot": "/srv" })),
            "/w/a.rs\n\nadditional permissions:\nwrite /srv"
        );
    }
}
