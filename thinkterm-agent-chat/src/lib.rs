//! A coding agent's conversation as a chat.
//!
//! A client (the phone) runs `thinkterm cli agent chat --pane N` on the
//! machine the pane lives on, on a channel of its own beside the mux
//! protocol, and the two exchange one JSON object per line: [`Op`]s from
//! the client, [`Ev`]s from the bridge. The bridge speaks each agent's own
//! interface -- Codex's app-server daemon, the extension ThinkTerm puts
//! into Pi, OpenCode's background service -- and tells what happens in
//! the shapes below (Claude Code too, through the mod ThinkTerm puts into
//! it), the same for
//! every agent. Nothing here is worded for a person: the client words it,
//! in the language it shows.

use serde::{Deserialize, Serialize};

#[cfg(any(all(feature = "soul-status", unix), all(feature = "host", windows)))]
#[path = "host/process.rs"]
mod process;
#[cfg(any(all(feature = "soul-status", unix), all(feature = "host", windows)))]
#[path = "host/ws.rs"]
mod ws;
// Soul runs on Linux and macOS alone.
#[cfg(all(feature = "soul-status", unix))]
#[path = "host/soul/gateway.rs"]
pub mod soul_gateway;

pub mod diff;
#[cfg(all(feature = "host", any(unix, windows)))]
pub mod host;
#[cfg(feature = "view")]
pub mod markdown;
#[cfg(any(feature = "view", all(feature = "host", any(unix, windows))))]
mod paths;
#[cfg(feature = "view")]
pub mod view;

/// A bridge question answered locally, before joining a Codex thread.
pub const CODEX_PICK: &str = "thinkterm:codex:pick:";
/// Keep the existing CodexThread wire error so older clients also stop retrying.
pub const CODEX_UNCERTAIN: &str = "Cannot confirm this pane's Codex conversation";

/// The command that has a running agent take ThinkTerm's extension in
/// anew: Pi's `/reload`; OMP's reloads only its plugins, and its
/// `/restart` the extensions too; Claude Code's `/reload-plugins`.
pub fn reload_command(agent_id: &str) -> &'static str {
    match agent_id {
        "omp" => "/restart",
        "claude" => "/reload-plugins",
        _ => "/reload",
    }
}

/// Whether a chat can be had with an agent, by the id its detection gives
/// it (`thinkterm_proto::AgentStatus::agent_id`).
pub fn chat_agent(agent_id: &str) -> bool {
    matches!(agent_id, "codex" | "soul" | "pi" | "omp" | "opencode" | "claude")
}

/// Claude command names can contain non-ASCII characters. A slash alone
/// and a path like /usr/bin are ordinary prompts on both ends.
#[cfg(any(feature = "host", feature = "view"))]
fn claude_command(text: &str) -> Option<&str> {
    let word = text.split_whitespace().next()?;
    let name = word.strip_prefix('/')?;
    (!name.is_empty() && !name.contains('/')).then_some(word)
}

/// Bumped when a line changes meaning. Either side ignores the fields it
/// does not know. 2: what is said may carry attachments, and the model
/// can be changed ([`Op::SetModel`], [`Ev::Models`]). 3: the agent says
/// what commands it takes ([`Ev::Commands`]), sent as what is said, and
/// how full its context is ([`Ev::Context`]). Added since, without a
/// bump (an older side lets them go): the pictures a call looked at
/// ([`Item::Command`], [`Item::Tool`]), a file shown on the client's
/// asking ([`Op::Open`], [`Ev::File`]), what a model is for
/// ([`ModelChoice::description`]), the work the agent runs beside the
/// conversation ([`Ev::Tasks`], [`Op::Task`]), notes of what the agent
/// tells as it works ([`NoteKind::Notice`], [`NoteKind::Retrying`],
/// [`NoteKind::Compacting`]), an ask for more than the agent's sandbox
/// lets it do ([`AskKind::Access`]; an older client shows no such ask),
/// how the Live Agent's Dreamer goes ([`Ev::Dreamer`]), which of the
/// agent's conversations a channel follows ([`Ev::Conversation`]).
pub const PROTOCOL: u32 = 3;
/// The longest line either side takes in.
pub const MAX_LINE: usize = 8 << 20;

/// Sent to clients that still request a workflow mutation.
pub const WORKFLOW_CONTROLS_UNAVAILABLE: &str =
    "Use the Soul terminal to control workflows. Its gateway cannot verify the active conversation for this action.";

/// What a client asks of the bridge.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    /// Say something to the agent: a turn of its own when the agent
    /// rests, added to the running one when it works. Pictures go along
    /// as pictures; other files, by their paths.
    Send {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<Attachment>,
        /// The phone's outgoing row, for Claude's acknowledgement or refusal.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_id: Option<String>,
        /// The conversation and last model refusal seen by the sender.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binding: Option<String>,
    },
    /// Stop the running turn.
    Interrupt,
    /// Answer what the agent asked ([`Ask::id`]) with one of its
    /// [`Ask::choices`]. A question ([`AskKind::Question`]) is answered
    /// with `accept` and `answers`: what was picked for each of its
    /// [`Ask::questions`], in order (several picks joined by ", ").
    Answer {
        ask: String,
        choice: Choice,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        answers: Vec<String>,
        /// Selected labels per question, preserved verbatim by native clients.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        selections: Vec<Vec<String>>,
    },
    /// Only a client that blocks sending during the picker and keeps
    /// queued drafts for manual retry may confirm a Codex conversation.
    PickCodex { ask: String, thread: String },
    /// History from before the oldest item sent so far.
    Older,
    /// Put ThinkTerm's extension into the agent, after an
    /// [`Ev::Error`] said one is needed ([`Need::PiExtension`]).
    Install,
    /// Have the agent running in the pane take in its extensions anew
    /// (Pi's `/reload`), as the bridge offered: an [`Ev::Error`] that
    /// `can_load`, or [`Ev::Outdated`].
    Reload,
    /// Talk to another model ([`ModelChoice::id`]), or think harder or
    /// less (one of its [`ModelChoice::efforts`]): from the next request
    /// on (Pi), or the next turn (Codex).
    SetModel {
        model: String,
        #[serde(default)]
        effort: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        binding: Option<String>,
    },
    /// Show the file at `path`, one the conversation named (sent, read,
    /// changed, a picture it looked at): absolute, or from where the agent
    /// was started. Answered by [`Ev::File`], by the bridge itself.
    Open { path: String },
    /// Legacy workflow control. Bridges refuse it until the gateway can
    /// validate the terminal binding when executing the action.
    Task {
        run: String,
        action: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<usize>,
    },
}

/// What the bridge says.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "ev", rename_all = "snake_case")]
pub enum Ev {
    /// Identity of a live terminal binding. A change invalidates conversation-local state.
    Binding {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_key: Option<String>,
    },
    /// The conversation this channel follows, where the agent names one
    /// (Codex's thread: `codex:<thread id>`), told before [`Ev::Hello`];
    /// empty when the one it followed went (its terminal left, or the
    /// thread closed), and the channel ends next. A client keeps what was
    /// not sent per conversation, and takes one it did not follow before
    /// as another. Unlike [`Ev::Binding`] it clears nothing in a client
    /// that does not know it: an older phone, which would wipe what was
    /// typed and not sent yet.
    Conversation { id: String },
    /// Claude can change sessions on a live channel. The draft key stays
    /// stable across model refusals while the binding for new sends changes.
    /// Older clients ignore this event and keep their existing composer.
    ClaudeState { binding: String, session_key: String },
    /// Completion of a specific native composer submission.
    Submission { request: String, accepted: bool },
    /// The terminal accepted an offer but its final outcome is unavailable.
    Unconfirmed,
    /// Live items replaced by their persisted transcript records.
    RemoveItems { ids: Vec<String> },
    /// The first line once the pane's conversation is found.
    Hello {
        protocol: u32,
        /// `codex`, `pi`, `omp`, `opencode`, `claude`.
        agent: String,
        /// The conversation's own name, when it has one.
        #[serde(default)]
        title: Option<String>,
        /// Picked among several that could each be the pane's: the client
        /// says so, since it may be the wrong one.
        #[serde(default)]
        guessed: bool,
    },
    /// Items, oldest first. With `reset` they replace all the client
    /// holds; without, they go before the oldest it holds (`Op::Older`).
    History {
        items: Vec<Item>,
        /// There is more before these.
        #[serde(default)]
        more: bool,
        #[serde(default)]
        reset: bool,
    },
    /// An item new or changed: it replaces the one with its id, or goes
    /// after all the others.
    Item {
        item: Item,
        /// Still being written: more of it comes, until it is sent without.
        #[serde(default, skip_serializing_if = "is_false")]
        partial: bool,
    },
    /// What the agent is doing, since when (unix seconds).
    State {
        state: AgentState,
        #[serde(default)]
        since: Option<u64>,
    },
    /// The agent waits for an answer.
    Ask { ask: Ask },
    /// What can be typed for the agent to do rather than read: `/compact`,
    /// a prompt template, a skill (`$review`). Sent as what is said
    /// ([`Op::Send`]); the bridge runs the ones the agent only takes in its
    /// terminal.
    Commands { commands: Vec<CommandInfo> },
    /// The model the agent talks to, how hard it thinks, and the others
    /// it could talk to.
    Models {
        #[serde(default)]
        current: Option<String>,
        #[serde(default)]
        effort: Option<String>,
        #[serde(default)]
        models: Vec<ModelChoice>,
    },
    /// How full the model's context is, and what fills it.
    Context { context: ContextInfo },
    /// What was asked was answered, here or anywhere else.
    Resolved { id: String },
    /// Something done that the client may want to tell (installed, sent).
    Done { what: Done },
    /// What the client asked could not be done; the chat goes on.
    /// `message` is the agent's own word on why, in English.
    Refused {
        message: String,
        /// Outgoing row rejected by the agent. Empty for a
        /// refusal unrelated to a row, absent on legacy bridges.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item_id: Option<String>,
    },
    /// The bridge cannot go on, or did not get started. `need` says what
    /// would help; `message` is the detail, in English, for a person who
    /// wants it.
    Error {
        #[serde(default)]
        need: Option<Need>,
        message: String,
        /// The extension is in place but not running in this agent, and
        /// the bridge can have the agent take it in ([`Op::Reload`]).
        #[serde(default, skip_serializing_if = "is_false")]
        can_load: bool,
    },
    /// The agent runs an older ThinkTerm extension than the one now in
    /// its folder: the chat goes on, without what is newer, until the
    /// agent takes it in ([`Op::Reload`]).
    Outdated,
    /// The agent runs no ThinkTerm extension yet, and the bridge is having
    /// it take one in by itself: what that waits for, said while the chat
    /// connects -- no problem to put right. A line of its own, as
    /// [`Ev::Worked`] is: a client that does not know it shows the chat
    /// connecting.
    Loading { wait: LoadWait },
    /// How long a turn worked, said after the last thing that came of it
    /// (the item `after`), where the client shows it. A line of its own,
    /// not an item: a client that does not know it lets it go, where an
    /// item it did not know would cost it the whole history it came in.
    Worked {
        id: String,
        after: String,
        seconds: u64,
        /// How fast its model wrote in it, in output tokens a second, from
        /// its first output to its last: where the agent says so (Soul) or
        /// its bridge timed it (Pi). None from one that cannot tell.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        speed: Option<u32>,
    },
    /// When things said and done came about (unix seconds), by item id:
    /// said after history, for what it holds. A line of its own, as
    /// [`Ev::Worked`] is.
    Times { times: Vec<(String, u64)> },
    /// How the agent takes its permission prompts, in its own word for it
    /// (Claude Code's `default`, `acceptEdits`, `plan`, `auto`): said by a
    /// bridge whose agent has such a mode, when it is known or changes.
    Mode { mode: String },
    /// The conversation's own name, after the greeting: given or changed
    /// (a rename), or taken off (none). Nothing else changes with it, as it
    /// would with a greeting said again.
    Title {
        #[serde(default)]
        title: Option<String>,
    },
    /// A file, as [`Op::Open`] asked for it.
    File { file: FileShown },
    /// Work the agent runs beside the conversation: its workflow runs,
    /// each with its agents. With `reset` they are all it runs or ran;
    /// without, each is new or taken in over the run of its id
    /// ([`TaskRun::merge`]): after the first time, a run is sent as what
    /// changed ([`TaskRun::partial`]). A line of its own, as [`Ev::Worked`]
    /// is.
    Tasks {
        runs: Vec<TaskRun>,
        #[serde(default, skip_serializing_if = "is_false")]
        reset: bool,
    },
    /// How the Dreamer goes, in a chat with Soul's Live Agent: the agent
    /// that looks around between the person's turns and reports what it
    /// found. None when it has none (any more).
    Dreamer { dreamer: Option<Dreamer> },
}

/// Soul's Dreamer, as the Live Agent's window says it goes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Dreamer {
    /// The model it runs on.
    #[serde(default)]
    pub model: String,
    /// When the run under way started (unix seconds); none between runs.
    #[serde(default)]
    pub running_since: Option<i64>,
    /// When it looks next (unix seconds). None while it looks, when it is
    /// done for the day, and when its next run is due already.
    #[serde(default)]
    pub next_at: Option<i64>,
    /// It ran all the day's runs: the next is tomorrow's.
    #[serde(default)]
    pub done_for_today: bool,
    /// How its last run went: `quiet`, `reported`, `failed`, `stopped`.
    #[serde(default)]
    pub last: Option<String>,
}

/// The most runs either side keeps of a conversation: the newest, a live
/// one always ([`TaskRun::is_final`]).
pub const TASKS_KEPT: usize = 50;
/// Maximum encoded size of one chat event on the mobile SSH transport.
pub const CHAT_LINE_BYTES: usize = 8 << 20;

/// Keep every live run, then fill the remaining places with recent history.
#[cfg(any(feature = "view", all(feature = "host", any(unix, windows))))]
pub(crate) fn retain_recent_tasks(runs: &mut Vec<TaskRun>) {
    runs.sort_by_key(|run| run.started_at_ms);
    let mut over = runs.len().saturating_sub(TASKS_KEPT);
    runs.retain(|run| {
        let drop = over > 0 && run.is_final();
        over -= usize::from(drop);
        !drop
    });
}

/// A run of work beside the conversation (Soul's workflow run), as the
/// agent tells it. Its fields and words are the agent's own, so that what
/// a client shows and asks of it ([`Op::Task`]) means what it does there.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRun {
    pub run_id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// `running`, `paused`, `completed`, `failed` or `stopped`.
    pub status: String,
    #[serde(default)]
    pub phases: Vec<TaskPhase>,
    #[serde(default)]
    pub agents: Vec<TaskAgent>,
    /// Unix milliseconds.
    #[serde(default)]
    pub started_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Only what changed since the run was last sent on this line
    /// ([`TaskRun::changes_since`]): the agents that changed, its
    /// description and phases only when they did -- left empty when not --
    /// and the rest as it is now. Taken in by [`TaskRun::merge`].
    #[serde(default, skip_serializing_if = "is_false")]
    pub partial: bool,
    /// Continuation of a phase list too large for one line. Ordinary
    /// updates still replace the phase list when they supply one.
    #[serde(default, skip_serializing_if = "is_false")]
    pub append_phases: bool,
}

/// A step of a run that its agents are filed under ([`TaskAgent::phase`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskPhase {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// One agent of a run.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskAgent {
    /// What [`Op::Task`] names it by.
    pub index: usize,
    pub label: String,
    /// The title of its [`TaskPhase`], when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    /// `waiting` (for a free slot), `running`, `completed`, `failed`,
    /// `skipped` (stopped alone; the run goes on) or `stopped` (with the
    /// run).
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Its try: past 1 when it started over.
    #[serde(default)]
    pub attempt: u32,
    /// Tokens its requests took, in and out, so far.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens: Option<u64>,
    /// Tool calls it finished, so far.
    #[serde(default)]
    pub tool_calls: u32,
    /// Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Its result is an earlier run's: it did not run in this one.
    #[serde(default, skip_serializing_if = "is_false")]
    pub cached: bool,
}

impl TaskRun {
    /// It ended, or says what this side does not know (a status a later
    /// agent adds) and is shown as ended: only `running` and `paused` are
    /// live, and change again.
    pub fn is_final(&self) -> bool {
        !matches!(self.status.as_str(), "running" | "paused")
    }

    /// It works now: neither paused nor ended.
    pub fn is_running(&self) -> bool {
        self.status == "running"
    }

    /// What changed since `before`, this run as last sent: a
    /// [`partial`](TaskRun::partial) run with the agents that differ, and
    /// the description and phases only when they changed. None when nothing
    /// did. A run of a hundred agents then sends the few whose counts
    /// moved, not all hundred every second. A description or phase list
    /// that became empty cannot go that way, where empty means unchanged:
    /// the whole run goes then.
    pub fn changes_since(&self, before: &TaskRun) -> Option<TaskRun> {
        if self == before {
            return None;
        }
        if (self.description.is_empty() && !before.description.is_empty())
            || (self.phases.is_empty() && !before.phases.is_empty())
        {
            return Some(TaskRun {
                partial: false,
                append_phases: false,
                ..self.clone()
            });
        }
        let agents = self
            .agents
            .iter()
            .filter(|agent| before.agent_at(agent.index).map(|at| &before.agents[at]) != Some(*agent))
            .cloned()
            .collect();
        let changed = |now: &String, was: &String| if now == was { String::new() } else { now.clone() };
        Some(TaskRun {
            run_id: self.run_id.clone(),
            name: self.name.clone(),
            description: changed(&self.description, &before.description),
            status: self.status.clone(),
            phases: if self.phases == before.phases { Vec::new() } else { self.phases.clone() },
            agents,
            started_at_ms: self.started_at_ms,
            finished_at_ms: self.finished_at_ms,
            result_preview: self.result_preview.clone(),
            error: self.error.clone(),
            partial: true,
            append_phases: false,
        })
    }

    /// `update` of this run taken in: in its place when whole; when
    /// [`partial`](TaskRun::partial), over it -- each of its agents in place
    /// of the one of that index, or added, and the description and phases
    /// kept where it left them empty.
    pub fn merge(&mut self, update: TaskRun) {
        if !update.partial {
            *self = update;
            return;
        }
        let TaskRun {
            run_id,
            name,
            description,
            status,
            phases,
            agents,
            started_at_ms,
            finished_at_ms,
            result_preview,
            error,
            partial: _,
            append_phases,
        } = update;
        self.run_id = run_id;
        self.name = name;
        if !description.is_empty() {
            self.description = description;
        }
        self.status = status;
        if append_phases {
            self.phases.extend(phases);
        } else if !phases.is_empty() {
            self.phases = phases;
        }
        let mut added = false;
        for agent in agents {
            match self.agent_at(agent.index) {
                Some(at) => self.agents[at] = agent,
                None => {
                    self.agents.push(agent);
                    added = true;
                }
            }
        }
        if added {
            self.agents.sort_by_key(|agent| agent.index);
        }
        self.started_at_ms = started_at_ms;
        self.finished_at_ms = finished_at_ms;
        self.result_preview = result_preview;
        self.error = error;
    }

    /// Where the agent of `index` is in [`TaskRun::agents`]. Soul numbers
    /// them from 0 in order, so that place is looked at first.
    fn agent_at(&self, index: usize) -> Option<usize> {
        if self.agents.get(index).is_some_and(|agent| agent.index == index) {
            return Some(index);
        }
        self.agents.iter().position(|agent| agent.index == index)
    }
}

impl TaskAgent {
    /// Still to do or doing: what may be stopped or started over.
    pub fn is_active(&self) -> bool {
        matches!(self.status.as_str(), "waiting" | "running")
    }
}

/// A file as a client shows it: its text (a code file's colours told),
/// or a picture of it, or why neither.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileShown {
    /// As [`Op::Open`] asked for it.
    pub path: String,
    /// How large it is, in bytes.
    #[serde(default)]
    pub size: u64,
    /// What it holds, when that is text: the start of it, at most
    /// [`FILE_TEXT_SHOWN`] bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// There is more of the text than is shown.
    #[serde(default, skip_serializing_if = "is_false")]
    pub cut: bool,
    /// The language its text is in, as the highlighter names it (`rust`,
    /// `markdown`); none when not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// How the text is coloured: byte ranges of it and what each is
    /// (`keyword`, `string`, `comment`, `function`, ...), in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spans: Vec<(u32, u32, String)>,
    /// A picture of it (JPEG, base64), when it is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<String>,
    /// Why it is not shown: `missing`, `folder`, `binary`, `too_big`,
    /// `unreadable`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// The most of a file's text [`Ev::File`] carries.
pub const FILE_TEXT_SHOWN: usize = 256 << 10;

impl Ev {
    /// An item, whole.
    pub fn item(item: Item) -> Self {
        Ev::Item { item, partial: false }
    }

    /// An item as far as it is written: more of it comes.
    pub fn partial(item: Item) -> Self {
        Ev::Item { item, partial: true }
    }
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// One thing in the conversation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Item {
    /// What the person said, and what they sent with it.
    User {
        id: String,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<Attachment>,
    },
    /// What the agent said, in Markdown.
    Text { id: String, text: String },
    /// What the agent thought, or the summary of it it gives.
    Thinking { id: String, text: String },
    /// A command it ran.
    Command {
        id: String,
        command: String,
        status: Status,
        /// The end of what it printed.
        #[serde(default)]
        output: String,
        #[serde(default)]
        exit: Option<i32>,
        /// What it looked at, when all it did was look (read a file,
        /// search, list a folder): such runs fold together.
        #[serde(default)]
        looks: Vec<Look>,
        /// The pictures it looked at (a picture file it read), each with
        /// where it is, so that it can be opened.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pictures: Vec<Attachment>,
    },
    /// Files it changed.
    Edit {
        id: String,
        status: Status,
        files: Vec<FileEdit>,
    },
    /// Another tool it used (an MCP tool, a web search, a sub-agent).
    Tool {
        id: String,
        name: String,
        #[serde(default)]
        detail: String,
        status: Status,
        /// The pictures that came of it (a picture looked at, a screenshot
        /// taken), as [`Item::Command::pictures`].
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pictures: Vec<Attachment>,
    },
    /// Something that happened to the conversation itself.
    Note {
        id: String,
        note: NoteKind,
        #[serde(default)]
        text: String,
    },
}

impl Item {
    pub fn id(&self) -> &str {
        match self {
            Item::User { id, .. }
            | Item::Text { id, .. }
            | Item::Thinking { id, .. }
            | Item::Command { id, .. }
            | Item::Edit { id, .. }
            | Item::Tool { id, .. }
            | Item::Note { id, .. } => id,
        }
    }
}

/// A file sent along with what was said, put on the agent's machine
/// first (a phone's go to `~/ThinkTerm_Uploads`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// Its name, as the person knows it.
    #[serde(default)]
    pub name: String,
    /// A picture, which the agent is shown as one; else a file whose path
    /// it is told.
    #[serde(default)]
    pub image: bool,
    /// Where it is on the agent's machine, when it is a file there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// A small picture of it (JPEG, base64), made by the bridge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb: Option<String>,
}

/// How full the model's context is: what the conversation takes of its
/// window, what that is made of, and what the session has used so far.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ContextInfo {
    /// Tokens the conversation takes of the window now; none while not
    /// known (before the first answer, just after a compaction).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used: Option<u64>,
    /// The model's window, in tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<u64>,
    /// What fills it, in tokens: estimated from what it holds, and adding
    /// up to `used` where that is known.
    #[serde(default)]
    pub parts: Vec<ContextPart>,
    /// Where the agent sums up older turns by itself, in tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compacts_at: Option<u64>,
    /// The session's tokens so far, every turn's.
    #[serde(default)]
    pub totals: Usage,
    /// The plan's usage limits as the agent last heard of them; none from
    /// an agent that does not say (or an account with none).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub limits: Vec<UsageLimit>,
}

/// One of the plan's usage limits: a window, how much of it is used, and
/// when it starts over.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UsageLimit {
    /// Which window: `five_hour`, `seven_day`, or another the agent names.
    pub kind: String,
    /// How much of it is used, 0 to 100.
    pub percent: f64,
    /// When it starts over, in unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextPart {
    pub kind: PartKind,
    pub tokens: u64,
}

/// What a part of the context is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartKind {
    /// The agent's own instructions.
    System,
    /// What the tools it may call are and take.
    Tools,
    /// The project's instructions (`AGENTS.md`) and what it is told of
    /// where it runs.
    Instructions,
    /// What the person said.
    User,
    /// What the agent said.
    Assistant,
    Thinking,
    /// Its tool calls and what came of them.
    ToolUse,
    /// Earlier turns, summed up.
    Summary,
    /// The conversation as a whole, from an agent that does not split it
    /// into who said what.
    Messages,
    #[serde(other)]
    Other,
}

/// Tokens used, every turn's together; each none when the agent does not
/// say.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<u64>,
    /// What it cost, in US dollars, as the agent reckons it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    /// Whether `input` counts the cached tokens too (as OpenAI's do), or
    /// only those read afresh (as Anthropic's, and the bridges that take
    /// the cached ones out): what the share of input the cache took is
    /// reckoned against. None from a bridge that does not say, whose share
    /// is not shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_in_input: Option<bool>,
}

impl Usage {
    /// The share of input the cache gave, 0 to 1: none where the bridge
    /// does not say how it counts input, or no cache was read or written
    /// (a provider that keeps none).
    pub fn cache_share(&self) -> Option<f32> {
        let read = self.cache_read.unwrap_or(0);
        let written = self.cache_write.unwrap_or(0);
        if read == 0 && written == 0 {
            return None;
        }
        let input = self.input.unwrap_or(0);
        let all = if self.cache_in_input? {
            input.max(read + written)
        } else {
            input + read + written
        };
        (all > 0).then(|| read as f32 / all as f32)
    }
}

/// A command the agent takes, as typed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandInfo {
    /// As typed, its sign included: `/compact`, `$skill`.
    pub name: String,
    /// What it does, in the agent's own words.
    #[serde(default)]
    pub description: String,
    /// What follows it ("<name>"); none for one that runs as it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<String>,
    /// What it is; none from a bridge that does not say, when its name
    /// tells (`$skill`, `/skill:name`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<CommandKind>,
}

/// What a command is, as the field groups them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandKind {
    /// Something the agent does: its own, or an extension's.
    Command,
    /// Instructions it takes up for what follows.
    Skill,
    /// Words written ahead, sent in the command's place.
    Prompt,
    #[serde(other)]
    Other,
}

/// A model the agent can be switched to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelChoice {
    /// What [`Op::SetModel`] names it by.
    pub id: String,
    /// As people know it ("GPT-5.5").
    #[serde(default)]
    pub name: String,
    /// How hard it can think, in the agent's own words ("low", "high");
    /// none when it cannot be told.
    #[serde(default)]
    pub efforts: Vec<String>,
    /// What it is for, in the agent's own words, when it says.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Running,
    Done,
    Failed,
    /// Turned down when it was asked about.
    Declined,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Look {
    pub kind: LookKind,
    /// The file or folder, or what was searched for.
    pub target: String,
    /// Where the file read is, when `target` names it only as it is shown
    /// (its name alone): what opens it ([`Op::Open`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LookKind {
    Read,
    Search,
    List,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEdit {
    pub path: String,
    pub added: u32,
    pub removed: u32,
    /// A unified diff, cut short when long.
    #[serde(default)]
    pub diff: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteKind {
    /// Earlier turns were summed up to make room.
    Compacted,
    /// The turn was stopped.
    Interrupted,
    /// The turn failed; `text` says how.
    Failed,
    /// What the agent tells of itself as it works, or what something other
    /// than the person (a sub-agent, a check of its goal) put in the
    /// conversation: `text`, in its own words.
    Notice,
    /// The model's service failed and the agent tries again: `text` is the
    /// try and how many it makes ("2 5"), and on a line of its own what
    /// failed. Taken back once an answer comes.
    Retrying,
    /// Earlier turns are being summed up to make room. Taken back once
    /// they are.
    Compacting,
    /// How long the turn worked: `text` is its seconds. Made by the view
    /// from [`Ev::Worked`]; never sent as an item.
    Worked,
    /// A kind this side does not know yet: shown as nothing.
    #[serde(other)]
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    Working,
    Idle,
    /// Waiting for a person's answer.
    Blocked,
}

/// A question the agent waits on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ask {
    pub id: String,
    pub kind: AskKind,
    /// A Codex request to connect to a host. Keep the wire kind `tool`
    /// so phones predating `access` can still show and answer the request.
    #[serde(default, skip_serializing_if = "is_false")]
    pub network_access: bool,
    /// The negative answer also stops the turn. Keep the wire choice
    /// `decline` so older phones can still receive the entire card.
    #[serde(default, skip_serializing_if = "is_false")]
    pub cancel_turn: bool,
    /// The command it would run, or the files it would change.
    pub body: String,
    /// Why, in the agent's words, and what a yes for the session lets pass
    /// from then on, where that is more than what is asked.
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    /// What it may be answered with here. None: the agent takes its answer
    /// only in its terminal (OMP's approvals), and the client points there.
    #[serde(default)]
    pub choices: Vec<Choice>,
    /// What a [`AskKind::Question`] asks, one or more questions at once.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<Question>,
}

/// A question the agent puts to the person, with the answers it offers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub question: String,
    /// A word or two for it ("Library").
    #[serde(default)]
    pub header: String,
    #[serde(default)]
    pub options: Vec<QuestionOption>,
    /// Several may be picked.
    #[serde(default)]
    pub multi: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskKind {
    /// May it run a command?
    Command,
    /// May it change files?
    Edit,
    /// May it use another tool (`body` names it)?
    Tool,
    /// It asks the person something ([`Ask::questions`]).
    Question,
    /// May it do more than its sandbox lets it: use the network, read or
    /// write files outside it (`body` lists them, a line each)?
    Access,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    Accept,
    /// Yes, and the same again without asking, for this session.
    AcceptForSession,
    Decline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Done {
    /// The extension is in place; the agent takes it in when it next
    /// starts or reloads.
    Installed,
}

/// What a load the bridge makes by itself ([`Ev::Loading`]) waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoadWait {
    /// Typed into the agent: it is taking the extension in.
    Typed,
    /// The agent is in a turn: it is typed once that ends.
    Turn,
    /// Something is typed in the agent's field, which is left as it is:
    /// it is typed once the field is empty.
    Field,
    /// The agent's field is not on its screen (a dialog, a menu): it is
    /// typed once the field is back.
    Screen,
    /// A reason this client does not know.
    #[serde(other)]
    Other,
}

/// What would let the chat work.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Need {
    /// Pi has no ThinkTerm extension yet: `Op::Install` puts it in.
    PiExtension,
    /// The extension is in place but this Pi started without it.
    PiRestart,
    /// No Codex app-server to talk to (an older Codex, or none running).
    CodexDaemon,
    /// The daemon has no conversation that is this pane's.
    CodexThread,
    /// No OpenCode service answers: none runs, or the TUI runs a private
    /// one where it cannot be read.
    OpenCodeService,
    /// The service has no session that is this pane's.
    OpenCodeSession,
    /// The pane runs OpenCode 1, which has no service to talk to.
    OpenCodeUpgrade,
    /// The pane is not on the machine the bridge runs on.
    NotHere,
    /// The pane runs no agent the chat knows.
    Unsupported,
    /// The machine's ThinkTerm has no bridge (an older one). Said by the
    /// client, which finds out when the command is missing.
    Bridge,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_round_trip() {
        let ev = Ev::item(Item::Command {
            id: "c1".into(),
            command: "cargo test".into(),
            status: Status::Done,
            output: "ok".into(),
            exit: Some(0),
            looks: vec![],
            pictures: Vec::new(),
        });
        let line = serde_json::to_string(&ev).unwrap();
        assert!(line.contains(r#""ev":"item""#) && line.contains(r#""kind":"command""#));
        assert_eq!(serde_json::from_str::<Ev>(&line).unwrap(), ev);

        let op: Op = serde_json::from_str(r#"{"op":"answer","ask":"7","choice":"accept_for_session"}"#).unwrap();
        assert_eq!(
            op,
            Op::Answer {
                ask: "7".into(),
                choice: Choice::AcceptForSession,
                answers: Vec::new(),
                selections: Vec::new(),
            }
        );
    }

    fn task_agent(index: usize, status: &str, tokens: u64) -> TaskAgent {
        TaskAgent {
            index,
            label: format!("agent {index}"),
            status: status.into(),
            tokens: Some(tokens),
            result_preview: Some("x".repeat(600)),
            ..Default::default()
        }
    }

    #[test]
    fn a_run_is_sent_again_as_what_changed_and_comes_out_whole() {
        let before = TaskRun {
            run_id: "wf".into(),
            name: "review".into(),
            description: "d".repeat(2000),
            status: "running".into(),
            phases: vec![TaskPhase { title: "Review".into(), detail: None }],
            agents: (0..100).map(|i| task_agent(i, "running", 10)).collect(),
            started_at_ms: 1,
            ..Default::default()
        };
        assert_eq!(before.changes_since(&before), None, "nothing changed: nothing sent");

        // Two agents' counts moved, one ended, and a new one began.
        let mut now = before.clone();
        now.agents[3].tokens = Some(20);
        now.agents[57].status = "completed".into();
        now.agents.push(task_agent(100, "waiting", 0));
        let update = now.changes_since(&before).unwrap();
        assert!(update.partial);
        assert_eq!(
            update.agents.iter().map(|agent| agent.index).collect::<Vec<_>>(),
            [3, 57, 100]
        );
        assert!(update.description.is_empty() && update.phases.is_empty());
        let line = serde_json::to_string(&Ev::Tasks { runs: vec![update.clone()], reset: false }).unwrap();
        let whole = serde_json::to_string(&Ev::Tasks { runs: vec![now.clone()], reset: false }).unwrap();
        assert!(line.len() * 20 < whole.len(), "{} of {}", line.len(), whole.len());

        let mut client = before.clone();
        client.merge(serde_json::from_str::<Ev>(&line).map(|ev| match ev {
            Ev::Tasks { mut runs, .. } => runs.remove(0),
            _ => unreachable!(),
        }).unwrap());
        assert_eq!(client, now);

        // The run ends: its new state and result come with the change.
        let mut ended = now.clone();
        ended.status = "completed".into();
        ended.finished_at_ms = Some(9);
        ended.result_preview = Some("done".into());
        client.merge(ended.changes_since(&now).unwrap());
        assert_eq!(client, ended);
        // A whole run is taken as it is.
        client.merge(before.clone());
        assert_eq!(client, before);

        // A description or phase list that became empty goes whole, where
        // empty would mean unchanged.
        for clear in [
            (|run: &mut TaskRun| run.description.clear()) as fn(&mut TaskRun),
            |run: &mut TaskRun| run.phases.clear(),
        ] {
            let mut cleared = before.clone();
            clear(&mut cleared);
            let update = cleared.changes_since(&before).unwrap();
            assert!(!update.partial && !update.append_phases);
            let mut client = before.clone();
            client.merge(update);
            assert_eq!(client, cleared);
        }
    }

    #[test]
    fn only_running_and_paused_runs_are_live() {
        let run = |status: &str| TaskRun { status: status.into(), ..Default::default() };
        assert!(!run("running").is_final() && run("running").is_running());
        assert!(!run("paused").is_final() && !run("paused").is_running());
        for over in ["completed", "failed", "stopped", "cancelled", ""] {
            assert!(run(over).is_final(), "{over}");
        }
    }

    #[test]
    fn fields_a_side_does_not_know_are_ignored() {
        let ev: Ev =
            serde_json::from_str(r#"{"ev":"hello","protocol":1,"agent":"pi","later":true}"#).unwrap();
        assert!(matches!(ev, Ev::Hello { guessed: false, title: None, .. }));
    }
}
