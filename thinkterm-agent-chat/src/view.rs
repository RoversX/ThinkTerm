//! The chat a client draws, made from what the bridge said: a row for each
//! thing said, what the agent did folded into one line each (looks at
//! files folded together), the question it waits on, and the state it is
//! in -- worded in the language the app shows.

use crate::markdown::{blocks, Block};
use crate::paths;
use crate::{
    diff, AgentState, Ask, AskKind, Attachment, Choice, CommandInfo, CommandKind, ContextInfo,
    Done, Dreamer, Ev, FileEdit, FileShown, Item, LoadWait, Look, LookKind, ModelChoice, Need,
    NoteKind, PartKind, Status, TaskAgent, TaskRun,
};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use thinkterm_i18n::{tr, tr_args, FluentArgs};

/// Items held at most; the oldest go first.
const ITEMS_KEPT: usize = 600;
/// Same limit as the mobile outbox, per pane. Only pending sends are kept.
const CLAUDE_SESSIONS_KEPT: usize = 4;
/// Lines of a command's output, and of the diffs of an edit, in its fold.
const OUTPUT_LINES: usize = 80;
const DIFF_LINES: usize = 400;
/// Characters of a command in its fold's line.
const COMMAND_CHARS: usize = 60;
/// Pictures under one line of what the agent did.
const PICTURES_SHOWN: usize = 8;
/// How long what was said is shown as on its way to a turn, at most
/// (seconds): an agent that never starts one is not waited on for good.
const TURN_COMING_MOST: u64 = 30;

/// Which part of a published view an incoming event invalidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewChange {
    Snapshot,
    LastReply,
    /// Only the work beside the conversation changed ([`Chat::tasks_line`],
    /// [`Chat::tasks_view`]): the rest of the view is as it was.
    Tasks,
}

#[derive(Debug, Serialize)]
pub struct ReplyUpdate {
    pub row: Row,
    pub writing: bool,
    /// Reset countdowns are time-dependent even when the bridge sent only text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<Vec<LimitView>>,
}

#[derive(Default)]
pub struct Chat {
    /// The pane it is with: in each view, so a client can tell a late
    /// view of the chat before from one of the chat it shows.
    pane: u32,
    agent: String,
    binding: Option<String>,
    session_key: Option<String>,
    title: Option<String>,
    guessed: bool,
    items: Vec<Item>,
    /// Previous user rows that cannot acknowledge an unresolved send on the next history replay.
    evicted_user_ids: HashSet<String>,
    /// The first work item from before a prepend that joined two runs.
    earlier_item: Option<String>,
    more: bool,
    loading_older: bool,
    state: Option<AgentState>,
    since: Option<u64>,
    asks: Vec<Ask>,
    problem: Option<(Option<Need>, String)>,
    /// The notice on show, and the words it gives back to the field.
    notice: Option<(u64, String, Option<String>)>,
    /// Folds the person opened, by row id.
    open: HashSet<String>,
    /// Items held at most: [`ITEMS_KEPT`], and as many more as the person
    /// asked for from before them (`Op::Older`), which are not let go
    /// again to make room.
    limit: usize,
    /// The protocol the bridge speaks ([`crate::PROTOCOL`]).
    protocol: u32,
    /// The model the agent talks to, how hard it thinks, and the others.
    models: Option<(Option<String>, Option<String>, Vec<ModelChoice>)>,
    /// How the agent takes its permission prompts, as its bridge said.
    mode: Option<String>,
    /// The small pictures the bridge sent, by key (`<item>#<n>`): the rows
    /// name them, and a client is given each once (`new_pictures`), not
    /// with every view.
    pictures: HashMap<String, String>,
    given: HashSet<String>,
    /// The commands the agent takes, as it said.
    commands: Vec<CommandInfo>,
    /// How full the context is, as the agent last said.
    context: Option<ContextInfo>,
    /// The bridge can have the agent take its extension in (`Op::Reload`).
    can_load: bool,
    /// The bridge is having the agent take its extension in by itself, and
    /// waits for this (`Ev::Loading`): said while the chat connects.
    loading: Option<LoadWait>,
    /// The agent runs an older extension than the one in its folder.
    outdated: bool,
    /// Its reload command was sent: the greeting of the extension taken
    /// in anew is told as done.
    reloading: bool,
    /// When each item came about (unix seconds): as the bridge says for
    /// history, else when it first came here.
    times: HashMap<String, u64>,
    /// The files the bridge showed ([`Ev::File`]) that no client has taken
    /// yet (`take_files`): each given once, not with every view.
    files: Vec<FileView>,
    /// The items still being written (`Ev::Item::partial`).
    writing: HashSet<String>,
    /// What was last refused as a command only the terminal takes: sent
    /// again as it is, it goes, as words (`/tmp is full` is no command).
    refused: Option<String>,
    /// Cut off, and being opened again by itself (`lost`): said as
    /// reconnecting, not as a chat that ended, until the bridge greets.
    again: bool,
    /// What the person said that the agent has not taken yet, oldest
    /// first: on show at once at the end, faded, until the item it becomes
    /// comes; marked when it did not go, to be sent again.
    outgoing: Vec<Outgoing>,
    /// Claude can switch sessions without closing the pane. Only the active
    /// session's rows belong in `outgoing`, where they can be shown or sent.
    parked: Vec<(String, PendingRows)>,
    sent_count: u64,
    /// What was said here while the agent worked, by the id of its row:
    /// put into the turn under way, or waiting for it to end.
    mid_turn: HashMap<String, MidTurn>,
    /// The last op that went to the bridge, when it was something said
    /// (`sent_as`): a refusal that comes next is of it.
    last_sent: Option<String>,
    /// Items of the person's that stand for something said here, by their
    /// id: shown under the id its outgoing row had, so the row stays.
    stand_ins: HashMap<String, String>,
    /// The last thing said that an item took, and that item's id: a bridge
    /// that shows what was said at once (Claude's) may still be refused it
    /// just after, and then it is put back as not sent.
    last_taken: Option<(String, Outgoing)>,
    /// The bridge greeted on this channel and has sent its history since:
    /// what is held goes only then, so that what the history shows arrived
    /// already is not sent twice.
    history_seen: bool,
    /// This channel has supplied the displayed history. A greeting that only
    /// updates its title can arrive without another history snapshot.
    history_loaded: bool,
    /// When the agent took what was said here (unix seconds), its turn not
    /// begun yet: shown as on its way meanwhile, for a while at most.
    taken_at: Option<u64>,
    /// The work the agent runs beside the conversation, as its bridge last
    /// told it ([`Ev::Tasks`]), oldest first.
    tasks: Vec<TaskRun>,
    /// Soul's Dreamer, in a chat with the Live Agent ([`Ev::Dreamer`]):
    /// shown with the work beside the conversation.
    dreamer: Option<Dreamer>,
    /// Counts the changes to `tasks` and `dreamer`.
    tasks_revision: u64,
}

/// What became of something said while the agent worked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MidTurn {
    /// Put into the turn under way (steering it).
    Added,
    /// Held by the agent till the turn under way ends (Claude Code's).
    Waiting,
}

/// Something said, on its way to the agent.
#[derive(Debug, Clone)]
struct Outgoing {
    id: String,
    text: String,
    attachments: Vec<Attachment>,
    /// Why it did not go, when it did not.
    failed: Option<String>,
    /// An explicit refusal cannot be acknowledged by matching history text.
    retry_only: bool,
    /// Nothing of this left the phone. Unless marked failed, it goes
    /// once the chat is connected (`take_held`).
    held: bool,
    /// The Claude session it was said in, when another is on show, and that
    /// one's older messages: only a newer one there shows it arrived.
    said_in: Option<(String, HashSet<String>)>,
}

/// The user's unresolved sends after the reopenable transcript has been evicted.
pub struct PendingSends {
    agent: String,
    protocol: u32,
    binding: Option<String>,
    session_key: Option<String>,
    sent_count: u64,
    active: PendingRows,
    parked: Vec<(String, PendingRows)>,
}

struct PendingRows {
    rows: Vec<(Outgoing, Option<u64>, Option<MidTurn>)>,
    previous_user_ids: HashSet<String>,
}

impl PendingSends {
    pub fn into_chat(self, pane: u32) -> Chat {
        let mut chat = Chat::new(pane, &self.agent);
        self.restore(&mut chat);
        chat
    }

    /// Restore before the greeting. The person may already have typed
    /// messages while the bridge was finding the thread.
    pub fn restore(self, chat: &mut Chat) {
        chat.protocol = self.protocol;
        chat.binding = self.binding;
        chat.session_key = self.session_key;
        chat.sent_count = chat.sent_count.max(self.sent_count);
        chat.parked = self.parked;
        self.active.restore(chat);
    }
}

impl PendingRows {
    fn restore(self, chat: &mut Chat) {
        chat.evicted_user_ids = self.previous_user_ids;
        let early = std::mem::take(&mut chat.outgoing);
        for (mut out, time, how) in self.rows {
            if !early.is_empty() {
                chat.sent_count += 1;
                out.id = format!("outgoing-{}", chat.sent_count);
            }
            if let Some(time) = time { chat.times.insert(out.id.clone(), time); }
            if let Some(how) = how { chat.mid_turn.insert(out.id.clone(), how); }
            chat.outgoing.push(out);
        }
        chat.outgoing.extend(early);
    }
}

#[derive(Debug, Serialize)]
pub struct ChatView {
    /// The pane the chat is with.
    pub pane: u32,
    /// The agent's name as people know it: "Codex".
    pub agent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binding: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
    /// The conversation's own name, or "".
    pub title: String,
    /// `connecting`, `working`, `idle`, `blocked`, `problem`.
    pub state: &'static str,
    pub state_label: String,
    /// Unix seconds the state began, when known.
    pub since: Option<u64>,
    /// While it works: what it is doing ("Writing", "Running cargo test").
    pub busy: Option<String>,
    /// While it works, or its turn is on its way: words the phone says it
    /// by instead, one after another a few seconds each
    /// (`chat-busy-words`). Empty otherwise.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub busy_words: Vec<String>,
    /// Said when the conversation was picked among several.
    pub guessed: Option<String>,
    pub rows: Vec<Row>,
    /// There is history before the first row.
    pub more: bool,
    pub more_label: String,
    pub loading_older: bool,
    pub ask: Option<AskView>,
    pub problem: Option<ProblemView>,
    /// Something to tell once: shown when `seq` is new.
    pub notice: Option<NoticeView>,
    pub placeholder: String,
    /// Words can be sent: while it connects too, as they are held and go
    /// once it is (`Chat::take_held`); not while something is wrong.
    pub can_send: bool,
    pub can_stop: bool,
    /// Files and pictures can be sent along (a bridge that takes them).
    pub can_attach: bool,
    /// The model it talks to, and what it could be switched to; none when
    /// the agent does not say.
    pub model: Option<ModelView>,
    /// What a `/` (or `$`) in the field offers.
    pub commands: Vec<CommandView>,
    /// How full the model's context is: the ring in the bar, and the sheet
    /// it opens. None when the agent does not say.
    pub context: Option<ContextView>,
    /// The agent runs an older ThinkTerm extension than the one in its
    /// folder: said over the field, with the button that loads the new
    /// one (`load`).
    pub outdated: Option<OutdatedView>,
    /// When each row came about (unix seconds), by its id, where known.
    pub times: HashMap<String, u64>,
    /// The rows of what the agent is still writing, by id: shown as they
    /// grow, or held back until whole, as the app is set to.
    pub writing: Vec<String>,
    /// The line that opens the work the agent runs beside the
    /// conversation; none while there is none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tasks: Option<TasksLine>,
}

#[derive(Debug, Serialize)]
pub struct OutdatedView {
    pub text: String,
    pub action: ActionView,
}

/// How full the context is, and what fills it.
#[derive(Debug, Serialize)]
pub struct ContextView {
    /// How much of the window is used, 0 to 1; none while not known.
    pub fill: Option<f32>,
    /// "ok", "high" (from 80%) or "full" (from 95%): the ring's colour.
    pub level: &'static str,
    /// "37%"; "–" while not known.
    pub percent: String,
    pub heading: String,
    /// "74.1k / 200k tokens".
    pub amount: String,
    /// What fills it, largest first, then what is free: shown on a tap of
    /// the row that says so (`breakdown`).
    pub parts: Vec<PartView>,
    pub breakdown: String,
    /// "Compacts by itself at 92%".
    pub compacts_at: Option<String>,
    /// How the parts were reckoned, or what the amount waits for.
    pub note: Option<String>,
    pub totals_heading: String,
    pub totals: Vec<StatView>,
    /// The plan's usage limits: "5-hour" -- "23% used · resets in 2h 13m",
    /// and a bar. None where the agent says none.
    pub limits_heading: String,
    pub limits: Vec<LimitView>,
    /// The button that compacts now, when the agent takes `/compact`.
    pub compact: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct PartView {
    /// What it is ("system", "user", ... or "free"): its colour.
    pub kind: &'static str,
    pub label: String,
    /// "12.3k".
    pub amount: String,
    /// Its share of the window (of what is used, when the window is not
    /// known), 0 to 1.
    pub share: f32,
    /// That share, as said: "6%".
    pub percent: String,
}

#[derive(Debug, Serialize)]
pub struct StatView {
    pub label: String,
    pub value: String,
}

/// One of the plan's usage limits, as said and as a bar.
#[derive(Debug, Serialize)]
pub struct LimitView {
    pub label: String,
    pub value: String,
    /// How much of it is used, 0 to 1: the bar.
    pub fill: f32,
    /// "ok", "high" (from 70%) or "full" (from 90%): the bar's colour.
    pub level: &'static str,
}

/// A command the field offers as it is typed.
#[derive(Debug, Serialize)]
pub struct CommandView {
    /// As typed: `/compact`.
    pub name: String,
    pub description: String,
    /// What follows it (`<name>`, or nothing said), when something may:
    /// a pick puts the command in the field for it rather than run it.
    pub args: Option<String>,
    /// Done by the client rather than sent: `model` opens the model menu.
    pub here: Option<&'static str>,
    /// `skill`, `command` or `prompt`: its icon, and the group it is in.
    pub kind: &'static str,
    /// Over the group it begins: "Skills". The commands come by group.
    pub group: String,
}

/// The model button and its menu: the models, each opening on how hard it
/// can think (a menu of its own), as iOS's menus nest.
#[derive(Debug, Serialize)]
pub struct ModelView {
    /// What the button says: "GPT-5.5 · High".
    pub label: String,
    /// "Model", over the models.
    pub models_heading: String,
    pub models: Vec<ModelOptionView>,
    /// "Thinking", over a model's efforts.
    pub efforts_heading: String,
}

#[derive(Debug, Serialize)]
pub struct ModelOptionView {
    /// What `set_model` takes.
    pub id: String,
    pub label: String,
    /// What it is for, in the agent's words, when it says.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// The one in use.
    pub current: bool,
    /// How hard it can think; the one in use marked, for the model in
    /// use. None: picked as it is.
    pub efforts: Vec<OptionView>,
}

#[derive(Debug, Serialize)]
pub struct OptionView {
    /// What `set_model` takes: a model's id, or an effort's own word.
    pub id: String,
    pub label: String,
    pub current: bool,
}

/// Something sent with what was said, as a client shows it.
#[derive(Debug, Serialize)]
pub struct AttachmentView {
    pub name: String,
    pub image: bool,
    /// The key of its small picture, when the bridge made one: given once
    /// (`Chat::new_pictures`).
    pub picture: Option<String>,
    /// Where it is on the agent's machine, when known.
    pub path: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Row {
    User {
        id: String,
        text: String,
        /// Pictures and files sent with it.
        attachments: Vec<AttachmentView>,
        /// Not taken by the agent yet: `sending`, shown faded, or
        /// `failed`, shown as not sent, to be tapped to send again.
        #[serde(skip_serializing_if = "Option::is_none")]
        sending: Option<&'static str>,
        /// Said under one that failed: what a tap does.
        #[serde(skip_serializing_if = "Option::is_none")]
        failed: Option<String>,
        /// Said while the agent worked: "Added to the current task", or
        /// "Sends when this turn ends".
        #[serde(skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    Text {
        id: String,
        blocks: Vec<Block>,
        /// The words as written, for the last reply of a turn: what a
        /// copy of the answer takes.
        #[serde(skip_serializing_if = "Option::is_none")]
        copy: Option<String>,
    },
    Fold {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        earlier_item: Option<String>,
        /// `think`, `look`, `run`, `edit`, `tool`, or `note`: a report
        /// something other than the person put in the conversation.
        icon: &'static str,
        label: String,
        /// `running`, `done`, `failed`, `declined`, `stopped`.
        state: &'static str,
        /// A word on how it went, when not simply well ("exit 1").
        badge: Option<String>,
        added: Option<u32>,
        removed: Option<u32>,
        open: bool,
        /// There is something to show when it opens.
        can_open: bool,
        /// What it shows, while open: what a closed one holds (outputs,
        /// diffs) is not sent again with each change of the chat.
        body: Option<FoldBody>,
        /// The pictures it looked at, under its line.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        pictures: Vec<AttachmentView>,
    },
    Note {
        id: String,
        text: String,
        /// Said at the side, small, as the end of a turn is ("Worked for
        /// 2m 49s"), rather than across the chat.
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        aside: bool,
        /// When the turn it ends was done (unix seconds), where known: the
        /// client says it in its own words for a time.
        #[serde(skip_serializing_if = "Option::is_none")]
        done: Option<u64>,
    },
    /// What the agent did between two things said, two things or more of
    /// it, as one line ("Ran 3 commands, edited a file") that opens on
    /// them, each a fold of its own.
    Group {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        earlier_item: Option<String>,
        /// `run`, `look`, `edit`, `tool` when all it did was of one kind;
        /// else `group`.
        icon: &'static str,
        label: String,
        /// `running`, `stopped`, `done`.
        state: &'static str,
        /// How many of them failed, when some did ("1 failed"); for one
        /// thing done, its own ("declined", "exit 1").
        badge: Option<String>,
        /// For one change done, the lines it added and took out.
        #[serde(skip_serializing_if = "Option::is_none")]
        added: Option<u32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        removed: Option<u32>,
        open: bool,
        /// Its folds, while open.
        rows: Vec<Row>,
        /// The pictures its folds looked at, under its line while it is
        /// closed (open, each fold shows its own).
        #[serde(skip_serializing_if = "Vec::is_empty")]
        pictures: Vec<AttachmentView>,
    },
}

#[derive(Debug, Serialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum FoldBody {
    Text { blocks: Vec<Block> },
    Output { text: String },
    /// `paths`, beside `lines`: the file each line opens, empty for one
    /// that opens none (a search, a folder).
    List {
        lines: Vec<String>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        paths: Vec<String>,
    },
    Diff { files: Vec<DiffFile> },
}

/// A file the bridge showed ([`Ev::File`]), as a client lays it out.
#[derive(Debug, Serialize)]
pub struct FileView {
    /// As it was asked for: what the client asked for, to match it.
    pub path: String,
    /// Its own name, over it.
    pub name: String,
    /// How large it is, in words ("12 KB").
    pub size: String,
    /// `code` (its lines, coloured), `markdown` (laid out), `picture`, or
    /// `none` (`note` says why).
    pub kind: &'static str,
    /// Code: its lines, each in runs of one colour.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<Vec<CodeRun>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<Block>,
    /// The picture (JPEG or PNG, base64).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picture: Option<String>,
    /// Why it is not shown, or that only its start is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A run of code in one colour: `k`, what it is (`keyword`, `string`,
/// `comment`, ...), none for plain.
#[derive(Debug, Serialize, PartialEq)]
pub struct CodeRun {
    pub t: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub k: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct DiffFile {
    pub path: String,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Serialize)]
pub struct DiffLine {
    /// `add`, `del`, `ctx`, `hunk`.
    pub t: &'static str,
    pub s: String,
}

#[derive(Debug, Serialize)]
pub struct AskView {
    pub id: String,
    /// "Permission".
    pub label: String,
    /// "Run this command?"
    pub question: String,
    pub body: String,
    pub reason: Option<String>,
    /// The full working directory for the approval.
    pub place: Option<String>,
    pub choices: Vec<ChoiceView>,
    /// With no choices: the label of the button that shows the terminal,
    /// where the agent takes its answer.
    pub terminal: Option<String>,
    /// What a question asks: picks are sent with the `accept` choice
    /// (`answer_questions`), a question's picks joined by ", ". One
    /// question that takes one pick is answered by tapping it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<QuestionView>,
}

#[derive(Debug, Serialize)]
pub struct QuestionView {
    pub question: String,
    /// "Library".
    pub header: String,
    /// Several may be picked.
    pub multi: bool,
    pub options: Vec<QuestionOptionView>,
}

#[derive(Debug, Serialize)]
pub struct QuestionOptionView {
    pub label: String,
    pub description: String,
}

#[derive(Debug, Serialize)]
pub struct ChoiceView {
    /// What `answer` is given: `accept`, `accept_for_session`, `decline`.
    pub id: &'static str,
    pub label: String,
    /// The one drawn as the main button.
    pub lead: bool,
}

#[derive(Debug, Serialize)]
pub struct ProblemView {
    pub text: String,
    /// The detail, in English, for whoever wants it.
    pub detail: String,
    pub action: Option<ActionView>,
}

#[derive(Debug, Serialize)]
pub struct ActionView {
    /// `install`, `load`, `retry`.
    pub id: &'static str,
    pub label: String,
}

#[derive(Debug, Serialize)]
pub struct NoticeView {
    pub seq: u64,
    pub text: String,
    /// What was typed and not sent: back in the field, to be put right.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kept: Option<String>,
}

/// The line at the chat's end that opens the work the agent runs beside
/// the conversation ([`TasksView`]).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TasksLine {
    /// "2 background tasks running", or paused, or finished.
    pub label: String,
    /// How many work now -- not paused, not ended: the line's spinner.
    pub running: usize,
    /// Changes with any of them: a sheet on show reads them again.
    pub revision: u64,
}

/// The work the agent runs beside the conversation, as a sheet shows it:
/// the runs going on, then those that ended, each with its phases and the
/// agents in each. A client keeps which groups and phases the person opened
/// or shut; `open` is how each is as the sheet opens.
#[derive(Debug, Serialize)]
pub struct TasksView {
    pub title: String,
    /// Something works now: the times it says change by the second, and
    /// the sheet reads it again as often. Not for a run that is paused.
    pub live: bool,
    pub groups: Vec<TaskGroupView>,
    /// Said while there is nothing.
    pub empty: String,
    pub phases_heading: String,
    pub agent_heading: String,
    pub tokens_heading: String,
    pub time_heading: String,
    /// Over what a run or an agent came to, and over why it failed.
    pub result_heading: String,
    pub error_heading: String,
    pub revision: u64,
}

#[derive(Debug, Serialize)]
pub struct TaskGroupView {
    /// `dreamer` (the Live Agent's Dreamer), `running` or `finished`.
    pub id: &'static str,
    /// "Running", "Finished 32".
    pub label: String,
    pub open: bool,
    pub runs: Vec<TaskRunView>,
}

#[derive(Debug, Serialize)]
pub struct TaskRunView {
    pub id: String,
    pub name: String,
    /// As the agent says it ([`TaskRun::status`]): its dot's colour.
    pub state: String,
    pub state_label: String,
    /// What it is: "Workflow".
    pub kind: String,
    /// How long it ran, or has so far: "1h 14m".
    pub elapsed: String,
    /// "30 agents".
    pub agents: String,
    /// "2.3M tokens"; none before any were counted.
    pub tokens: Option<String>,
    pub description: String,
    pub result: Option<String>,
    pub error: Option<String>,
    pub phases: Vec<TaskPhaseView>,
}

#[derive(Debug, Serialize)]
pub struct TaskPhaseView {
    /// What a client keeps it open or shut by.
    pub id: String,
    pub title: String,
    pub detail: Option<String>,
    /// Its agents that ended, of all of them: "7/21".
    pub count: String,
    pub open: bool,
    /// Each of its agents' status, in order: the row of squares.
    pub cells: Vec<String>,
    pub agents: Vec<TaskAgentView>,
}

/// One agent of a run. In the sheet's list, only what its row shows: a
/// list of a hundred agents read every second does not carry each one's
/// result along. Its own page ([`Chat::task_agent_page`]) has the rest.
#[derive(Debug, Serialize)]
pub struct TaskAgentView {
    pub index: usize,
    pub label: String,
    /// As the agent says it ([`TaskAgent::status`]): its square's colour.
    pub state: String,
    pub state_label: String,
    /// "192k"; empty before any were counted.
    pub tokens: String,
    /// How long it ran, or has so far: "18m 43s"; empty while it waits.
    pub time: String,
    /// What else is known of it: its model, its try, its tool calls.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub facts: Vec<StatView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One agent of a run on its own page: all of [`TaskAgentView`].
#[derive(Debug, Serialize)]
pub struct TaskAgentPage {
    pub agent: TaskAgentView,
    /// It works now: its time changes by the second, and the page reads it
    /// again as often.
    pub live: bool,
}

impl Chat {
    pub fn into_pending_sends(mut self) -> Option<PendingSends> {
        if self.outgoing.is_empty() && self.parked.is_empty() {
            return None;
        }
        Some(PendingSends {
            active: self.take_pending_rows(), parked: self.parked,
            agent: self.agent, protocol: self.protocol, binding: self.binding,
            session_key: self.session_key, sent_count: self.sent_count,
        })
    }

    fn take_pending_rows(&mut self) -> PendingRows {
        // An old identical message must not acknowledge a newer send on replay.
        let uncertain: HashSet<&str> = self.outgoing.iter().filter(|out| !out.held)
            .map(|out| out.text.trim()).collect();
        if !uncertain.is_empty() {
            for item in &self.items {
                if let Item::User { id, text, .. } = item {
                    if uncertain.contains(uploads_named(text).0.trim()) {
                        self.evicted_user_ids.insert(id.clone());
                    }
                }
            }
        }
        let rows = std::mem::take(&mut self.outgoing).into_iter().map(|out| {
            let time = self.times.remove(&out.id);
            let how = self.mid_turn.remove(&out.id);
            (out, time, how)
        }).collect();
        PendingRows { rows, previous_user_ids: std::mem::take(&mut self.evicted_user_ids) }
    }

    fn switch_claude_session(&mut self, old: String, next: &str) {
        let returning = self.parked.iter().position(|(key, _)| key == next)
            .map(|at| self.parked.remove(at).1);
        let mut leaving = self.take_pending_rows();
        // What was said stays on show, for the person to send again. Only a
        // command under way goes: its answer may still come (`/clear`).
        let (commands, said): (Vec<_>, Vec<_>) = leaving.rows.into_iter().partition(|(out, ..)| {
            !out.retry_only && out.attachments.is_empty() && crate::claude_command(&out.text).is_some()
        });
        leaving.rows = commands;
        let said_in = (old.clone(), leaving.previous_user_ids.clone());
        if !leaving.rows.is_empty() {
            if self.parked.len() == CLAUDE_SESSIONS_KEPT {
                self.parked.remove(0);
            }
            self.parked.push((old, leaving));
        }
        self.last_sent = None;
        self.last_taken = None;
        self.taken_at = None;
        self.title = None;
        self.context = None;
        self.stand_ins.clear();
        self.items.clear();
        self.asks.clear();
        self.times.clear();
        self.mid_turn.clear();
        self.pictures.clear();
        self.shown_again();
        self.history_seen = false;
        self.history_loaded = false;
        if let Some(rows) = returning {
            rows.restore(self);
        }
        for (mut out, time, _) in said {
            out.said_in.get_or_insert_with(|| said_in.clone());
            if let Some(time) = time { self.times.insert(out.id.clone(), time); }
            self.outgoing.push(out);
        }
    }

    pub fn new(pane: u32, agent: &str) -> Self {
        Self {
            pane,
            agent: agent.to_string(),
            limit: ITEMS_KEPT,
            ..Default::default()
        }
    }

    /// Takes in one of the bridge's lines. Anything else on the channel
    /// (a login shell's greeting) is left aside: false.
    pub fn line(&mut self, line: &str) -> bool {
        self.line_change(line).is_some()
    }

    pub fn line_change(&mut self, line: &str) -> Option<ViewChange> {
        let ev = serde_json::from_str::<Ev>(line.trim()).ok()?;
        Some(self.event_change(ev))
    }

    pub fn event_change(&mut self, ev: Ev) -> ViewChange {
        if let Ev::Tasks { .. } | Ev::Dreamer { .. } = ev {
            self.apply(ev);
            return ViewChange::Tasks;
        }
        // Replacing an existing reply during a turn leaves earlier rows and
        // their copy buttons intact. Its first timestamp needs a snapshot.
        let change = match (&ev, self.items.last()) {
            (Ev::Item { item: Item::Text { id, .. }, .. }, Some(Item::Text { id: last, .. }))
                if id == last && self.times.contains_key(id) && self.state == Some(AgentState::Working)
                    && self.outgoing.is_empty() => ViewChange::LastReply,
            _ => ViewChange::Snapshot,
        };
        let previous_len = self.items.len();
        self.apply(ev);
        // A Worked note may have put the history over its limit. Replacing
        // the tail then also trims the head and changes the older-page flag.
        if self.items.len() == previous_len { change } else { ViewChange::Snapshot }
    }

    /// After a burst consisting solely of `LastReply` changes, lay out just
    /// the final reply using the same Markdown parser as the complete view.
    pub fn last_reply_update(&self) -> Option<ReplyUpdate> {
        let item = self.items.last()?;
        let Item::Text { id, .. } = item else { return None };
        if self.state != Some(AgentState::Working) || !self.outgoing.is_empty() {
            return None;
        }
        let limits = self.context.as_ref()
            .filter(|c| c.limits.iter().any(|l| l.resets_at.is_some()))
            .map(|c| c.limits.iter().map(limit_view).collect());
        Some(ReplyUpdate { row: self.row(item, false)?, writing: self.writing.contains(id), limits })
    }

    pub fn binding(&self) -> Option<&str> {
        self.binding.as_deref()
    }

    pub fn apply(&mut self, ev: Ev) {
        match ev {
            Ev::RemoveItems { ids } => {
                let removed: HashSet<_> = ids.into_iter().collect();
                if self.agent == "claude" {
                    self.outgoing.retain(|out| !removed.contains(&out.id));
                    // /clear or /resume may finish after the session has changed.
                    for (_, pending) in &mut self.parked {
                        pending.rows.retain(|(out, ..)| !removed.contains(&out.id));
                    }
                    self.parked.retain(|(_, pending)| !pending.rows.is_empty());
                }
                self.items.retain(|item| !removed.contains(item.id()));
                self.writing.retain(|id| !removed.contains(id));
                self.times.retain(|id, _| !removed.contains(id));
            }
            Ev::Submission { .. } => {}
            Ev::Tasks { runs, reset } => {
                if reset {
                    self.tasks.clear();
                }
                for mut run in runs {
                    match self.tasks.iter_mut().find(|known| known.run_id == run.run_id) {
                        Some(known) => known.merge(run),
                        // What changed of a run not had here is all there
                        // is of it: shown as far as it goes.
                        None => {
                            run.partial = false;
                            self.tasks.push(run);
                        }
                    }
                }
                crate::retain_recent_tasks(&mut self.tasks);
                self.tasks_revision += 1;
            }
            Ev::Dreamer { dreamer } => {
                if self.dreamer != dreamer {
                    self.dreamer = dreamer;
                    self.tasks_revision += 1;
                }
            }
            Ev::Unconfirmed => self.notify(tr("chat-submission-unconfirmed")),
            Ev::ClaudeState { binding, session_key } => {
                if self.binding.as_ref() != Some(&binding) {
                    // The initial binding belongs to this subscription.
                    // What was typed during discovery has not left the phone.
                    let previous = self.session_key.take().filter(|old| old != &session_key);
                    for out in &mut self.outgoing {
                        if previous.is_some() || (self.binding.is_some() && out.held) {
                            // A send that left the phone may still be confirmed
                            // by the original session's history on return.
                            out.retry_only |= out.held;
                            out.held = false;
                            out.failed.get_or_insert_with(|| "Check the Claude session and model before resending.".into());
                        }
                    }
                    if let Some(old) = previous {
                        self.switch_claude_session(old, &session_key);
                    }
                    self.binding = Some(binding);
                    self.session_key = Some(session_key);
                }
            }
            Ev::Binding { id, session_key } => {
                if self.binding.as_ref() != Some(&id) {
                    *self = Self::new(self.pane, &self.agent);
                    self.binding = Some(id);
                }
                self.session_key = session_key;
            }
            Ev::Conversation { id } => {
                if self.binding.as_ref() != Some(&id) {
                    // Another conversation than the one followed, or none
                    // ("": it went): nothing of that one's is this one's. A
                    // chat that followed none yet (just opened, or kept from
                    // a bridge that could not name it) keeps what it holds:
                    // typed while the channel opened, or not sent before.
                    if self.binding.is_some() {
                        *self = Self::new(self.pane, &self.agent);
                    }
                    self.binding = Some(id);
                }
                // Set this after the reset. Native composers park attachments
                // by session_key, and a closed channel owns no draft.
                self.session_key = self.binding.clone().filter(|id| !id.is_empty());
            }
            Ev::Hello {
                agent,
                title,
                guessed,
                protocol,
            } => {
                // What is held was said to this agent, in the conversation
                // on show: one picked among several, or another agent in the
                // pane, is not sure to be it -- left for the person to send.
                if guessed || (self.protocol != 0 && agent != self.agent) {
                    self.give_up("the conversation changed");
                    self.history_loaded = false;
                }
                self.history_seen = false;
                self.agent = agent;
                self.protocol = protocol;
                // An extension's greeting is taken as current; the bridge
                // says after it when it is not (`Ev::Outdated`).
                self.outdated = false;
                // None is a conversation with no name (a new one, or one
                // whose name was taken off).
                self.title = title;
                // Said again on a rename, as not guessed: what was picked
                // among several stays so until a new channel.
                self.guessed |= guessed;
                self.problem = None;
                self.loading = None;
                self.again = false;
                // Said again after the greeting when known: one from before
                // (the agent started again in the pane) is not taken as it.
                self.mode = None;
                self.state.get_or_insert(AgentState::Idle);
                if std::mem::take(&mut self.reloading) {
                    let mut args = FluentArgs::new();
                    args.set("agent", display_name(&self.agent));
                    self.notify(tr_args("chat-reloaded", &args));
                }
            }
            Ev::History { mut items, more, reset } => {
                self.earlier_item = if !reset && items.last().is_some_and(is_work) {
                    self.items
                        .first()
                        .filter(|item| is_work(item))
                        .map(|item| item.id().to_owned())
                } else {
                    None
                };
                // Only an item new to the chat can be what was said here
                // just now: one held already, or from older pages, came
                // before it, whatever its words.
                let known: HashSet<String> = self.items.iter().map(|item| item.id().to_string()).collect();
                for item in &mut items {
                    self.keep_pictures(item);
                    if reset && !known.contains(item.id()) {
                        self.taken(item, false);
                    }
                }
                if reset {
                    self.evicted_user_ids.clear();
                    self.history_seen = true;
                    self.history_loaded = true;
                    self.items = items;
                    let held: HashSet<&str> = self.items.iter().map(Item::id).collect();
                    self.stand_ins.retain(|id, _| held.contains(id.as_str()));
                    self.limit = ITEMS_KEPT;
                    self.let_go_of_pictures();
                    self.writing.clear();
                    // The conversation from the start: what it still asks is
                    // said again after it (an agent restarted asks nothing
                    // of before).
                    self.asks.clear();
                } else {
                    // Asked for: kept, whatever the room.
                    self.limit = self.limit.max(self.items.len()) + items.len();
                    let mut all = items;
                    all.append(&mut self.items);
                    self.items = all;
                }
                self.more = more;
                self.loading_older = false;
                self.trim();
            }
            Ev::Item { mut item, partial } => {
                self.keep_pictures(&mut item);
                let id = item.id().to_string();
                if matches!(item, Item::User { .. }) {
                    let fresh = !self.items.iter().any(|held| held.id() == id);
                    self.taken(&item, fresh);
                }
                // Only a turn under way writes: one sent after it ended (a
                // last flush after a stop) is all there is of it.
                if partial && self.state == Some(AgentState::Working) {
                    self.writing.insert(id.clone());
                } else {
                    self.writing.remove(&id);
                }
                // As it comes: the bridge says when only for history.
                self.times.entry(id).or_insert_with(now);
                match self.items.iter_mut().rev().find(|held| held.id() == item.id()) {
                    Some(held) => *held = item,
                    None => self.items.push(item),
                }
                self.trim();
            }
            Ev::State { state, since } => {
                if self.state != Some(state) {
                    self.since = since;
                }
                self.state = Some(state);
                if state != AgentState::Idle {
                    self.taken_at = None;
                } else {
                    // The turn is over: what waited for it goes now, as said
                    // after it; what was to join it and was not taken yet
                    // starts one of its own.
                    let outgoing: HashSet<&str> = self.outgoing.iter().map(|out| out.id.as_str()).collect();
                    self.mid_turn.retain(|id, how| *how == MidTurn::Added && !outgoing.contains(id.as_str()));
                }
                // At rest, nothing is still being written: what was is all
                // there will be of it (a turn stopped mid-sentence).
                if state != AgentState::Working {
                    self.writing.clear();
                }
            }
            Ev::Models { current, effort, models } => self.models = Some((current, effort, models)),
            Ev::Commands { commands } => self.commands = commands,
            Ev::Context { context } => self.context = Some(context),
            Ev::Ask { ask } => {
                if self.agent == "codex" && ask.id.starts_with(crate::CODEX_PICK) {
                    self.give_up("the Codex conversation is not confirmed");
                }
                self.asks.retain(|held| held.id != ask.id);
                self.asks.push(ask);
            }
            Ev::Resolved { id } => {
                // Conversation may just have restored held rows. Choosing
                // history to view is not consent to send them.
                if self.agent == "codex" && id.starts_with(crate::CODEX_PICK) {
                    self.give_up("the Codex conversation needed confirmation");
                }
                self.asks.retain(|held| held.id != id);
            }
            Ev::Done { what: Done::Installed } => {
                let mut args = FluentArgs::new();
                args.set("agent", display_name(&self.agent));
                args.set("command", crate::reload_command(&self.agent));
                self.notify(tr_args("chat-installed", &args));
                self.problem = Some((Some(Need::PiRestart), String::new()));
            }
            Ev::Refused { message, item_id } => {
                // A late refusal can quote the previous session's command.
                if let Some(id) = &item_id {
                    if let Some((out, ..)) = self.parked.iter_mut()
                        .flat_map(|(_, pending)| &mut pending.rows)
                        .find(|(out, ..)| &out.id == id)
                    {
                        out.retry_only = true;
                        return;
                    }
                    if self.agent == "claude" && id.starts_with("outgoing-") {
                        // A command may already have left the bounded session
                        // cache. Only show its error in a known owning session.
                        let Some(out) = self.outgoing.iter_mut().find(|out| &out.id == id) else {
                            return;
                        };
                        if out.said_in.as_ref().is_some_and(|(key, _)| Some(key) != self.session_key.as_ref()) {
                            out.retry_only = true;
                            return;
                        }
                    }
                }
                // What was refused may be the older history asked for, the
                // reload sent, or what was just said: then marked as not
                // sent.
                let theirs = self.loading_older || self.reloading;
                self.loading_older = false;
                self.reloading = false;
                if let Some(id) = item_id {
                    self.not_sent(&id, &message);
                } else if let Some(id) = self.last_sent.take().filter(|_| !theirs) {
                    self.refused_send(&id, &message);
                }
                let mut args = FluentArgs::new();
                args.set("why", message);
                self.notify(tr_args("chat-refused", &args));
            }
            Ev::Error { need, message, can_load } => {
                // A card the person can act on (Load, Install) may still
                // lead to the chat: what is held waits for it.
                if can_load || matches!(need, Some(Need::PiRestart | Need::PiExtension)) {
                    self.unsure("the chat stopped");
                } else {
                    self.give_up("the chat stopped");
                }
                self.problem = Some((need, message));
                self.can_load = can_load;
                self.loading = None;
                self.writing.clear();
            }
            Ev::Outdated => self.outdated = true,
            // Nothing to put right: it connects once the agent takes it.
            Ev::Loading { wait } => {
                self.loading = Some(wait);
                self.problem = None;
                self.can_load = false;
                // A bridge saying so is a channel that is back.
                self.again = false;
            }
            Ev::Times { times } => self.times.extend(times),
            Ev::Mode { mode } => self.mode = Some(mode),
            Ev::Title { title } => self.title = title,
            Ev::File { file } => self.files.push(file_view(file)),
            // Put after what it follows; with that not held, let go.
            Ev::Worked {
                id,
                after,
                seconds,
                speed,
            } => {
                self.items.retain(|item| item.id() != id);
                if let Some(at) = self.items.iter().rposition(|item| item.id() == after) {
                    // The seconds, and how fast its model wrote where told.
                    let text = match speed {
                        Some(speed) => format!("{seconds} {speed}"),
                        None => seconds.to_string(),
                    };
                    self.items.insert(
                        at + 1,
                        Item::Note {
                            id,
                            note: NoteKind::Worked,
                            text,
                        },
                    );
                }
            }
        }
    }

    /// The channel to the bridge ended: `missing` when the host's ThinkTerm
    /// has no bridge (an older one).
    pub fn ended(&mut self, missing: bool, reason: &str) {
        self.give_up(reason);
        self.history_loaded = false;
        self.taken_at = None;
        if missing {
            self.problem = Some((Some(Need::Bridge), reason.to_string()));
        } else if self.problem.is_none() {
            self.problem = Some((None, reason.to_string()));
        }
        self.again = false;
        self.asks.clear();
        // What came of a reply is all there will be on this channel.
        self.writing.clear();
    }

    /// The channel to the bridge went, and is being opened again by itself
    /// (the connection redials, or the channel is opened anew after a
    /// wait): said as reconnecting, what was held still on show, nothing
    /// asked of the person.
    pub fn lost(&mut self) {
        self.unsure("the connection dropped");
        self.taken_at = None;
        self.history_seen = false;
        self.history_loaded = false;
        self.problem = None;
        self.state = None;
        self.asks.clear();
        self.writing.clear();
        self.loading_older = false;
        self.again = true;
    }

    /// Cut off and said as reconnecting (`lost`), not yet greeted again.
    pub fn reconnects(&self) -> bool {
        self.again && self.problem.is_none()
    }

    /// The bridge (or the channel's end) said what is wrong: a channel
    /// opened again would only say it again.
    pub fn has_problem(&self) -> bool {
        self.problem.is_some()
    }

    /// Shown again after the chat was left a while (kept, not made anew):
    /// what it hands a client once (small pictures, files, a notice) is
    /// handed the new one again, or not at all.
    pub fn shown_again(&mut self) {
        self.given.clear();
        self.files.clear();
        self.notice = None;
        self.refused = None;
    }

    /// A new channel is on its way: what was held stays on show until
    /// the bridge sends it again.
    pub fn reconnecting(&mut self) {
        // What went on the channel before is not sure to have reached the
        // agent; what is held goes on the new one.
        self.unsure("the chat was opened again");
        self.last_sent = None;
        self.taken_at = None;
        self.history_seen = false;
        self.history_loaded = false;
        self.problem = None;
        self.state = None;
        self.asks.clear();
        self.loading_older = false;
        self.guessed = false;
        // The channel to come says them again, if its agent still does.
        self.commands.clear();
        self.context = None;
        self.can_load = false;
        self.loading = None;
        self.outdated = false;
        self.reloading = false;
        self.writing.clear();
    }

    /// The small pictures in `item`, kept by key and taken out of it.
    fn keep_pictures(&mut self, item: &mut Item) {
        let (id, pictures) = match item {
            Item::User { id, attachments, .. } => (id, attachments),
            Item::Command { id, pictures, .. } | Item::Tool { id, pictures, .. } => (id, pictures),
            _ => return,
        };
        for (n, sent) in pictures.iter_mut().enumerate() {
            if let Some(thumb) = sent.thumb.take() {
                self.pictures.insert(format!("{id}#{n}"), thumb);
            }
        }
    }

    /// The files the bridge showed since they were last taken, each once: a
    /// client shows them, and the next view does not carry them again.
    pub fn take_files(&mut self) -> Vec<FileView> {
        std::mem::take(&mut self.files)
    }

    /// The small pictures of items no longer held let go: a long chat of
    /// screenshots does not keep them all.
    fn let_go_of_pictures(&mut self) {
        let held: HashSet<&str> = self.items.iter().map(Item::id).collect();
        let kept = |key: &String| key.rsplit_once('#').is_some_and(|(id, _)| held.contains(id));
        self.pictures.retain(|key, _| kept(key));
        self.given.retain(kept);
    }

    /// The pictures of item `id`, as a client shows them: each by the key
    /// of its small picture, when there is one.
    fn picture_views(&self, id: &str, pictures: &[Attachment]) -> Vec<AttachmentView> {
        pictures
            .iter()
            .enumerate()
            .map(|(n, picture)| {
                let key = format!("{id}#{n}");
                AttachmentView {
                    name: picture.name.clone(),
                    image: true,
                    picture: self.pictures.contains_key(&key).then_some(key),
                    path: picture.path.clone(),
                }
            })
            .collect()
    }

    /// The pictures `items` looked at, together: the newest
    /// [`PICTURES_SHOWN`], in order.
    fn pictures_of(&self, items: &[Item]) -> Vec<AttachmentView> {
        let mut all = Vec::new();
        for item in items {
            if let Item::Command { id, pictures, .. } | Item::Tool { id, pictures, .. } = item {
                all.extend(self.picture_views(id, pictures));
            }
        }
        if all.len() > PICTURES_SHOWN {
            all.drain(..all.len() - PICTURES_SHOWN);
        }
        all
    }

    /// The small pictures no view has been given yet, by key, as `rows`
    /// name them: each once.
    pub fn new_pictures(&mut self) -> Vec<(String, String)> {
        let fresh: Vec<(String, String)> = self
            .pictures
            .iter()
            .filter(|(key, _)| !self.given.contains(*key))
            .map(|(key, data)| (key.clone(), data.clone()))
            .collect();
        self.given.extend(fresh.iter().map(|(key, _)| key.clone()));
        fresh
    }

    pub fn toggle(&mut self, id: &str) {
        if let Some(first) = id.strip_prefix("group:") {
            // A group open (by itself, or for a fold open in it) closes
            // with its folds.
            let members = self.run_from(first);
            let open = self.open.contains(id) || members.iter().any(|member| self.open.contains(member));
            if open {
                self.open.remove(id);
                for member in &members {
                    self.open.remove(member);
                }
            } else {
                self.open.insert(id.to_string());
            }
            return;
        }
        if !self.open.remove(id) {
            self.open.insert(id.to_string());
        } else if let Some(group) = self.group_holding(id) {
            // A fold closed in a group open for its sake: the group stays
            // open under the finger.
            self.open.insert(group);
        }
    }

    /// The group a fold is shown in, when its run of work is one: two
    /// things done or more (looks in a row are one).
    fn group_holding(&self, id: &str) -> Option<String> {
        let at = self.items.iter().position(|item| item.id() == id)?;
        if !is_work(&self.items[at]) {
            return None;
        }
        let mut start = at;
        while start > 0 && is_work(&self.items[start - 1]) {
            start -= 1;
        }
        // As `work_rows` makes them: a fold each, a run of looks one; two
        // or more are a group.
        let mut folds = 0;
        let mut looking = false;
        for item in self.items[start..].iter().take_while(|item| is_work(item)) {
            match item {
                Item::Command { looks, .. } if !looks.is_empty() => {
                    folds += usize::from(!looking);
                    looking = true;
                }
                _ => {
                    folds += 1;
                    looking = false;
                }
            }
        }
        (folds >= 2).then(|| format!("group:{}", self.items[start].id()))
    }

    /// The ids of the work done in a row from item `first` on.
    fn run_from(&self, first: &str) -> Vec<String> {
        let Some(at) = self.items.iter().position(|item| item.id() == first) else {
            return Vec::new();
        };
        self.items[at..]
            .iter()
            .take_while(|item| is_work(item))
            .map(|item| item.id().to_string())
            .collect()
    }

    pub fn loading_older(&mut self) {
        self.loading_older = true;
    }

    /// The ask for older history did not go out.
    pub fn older_failed(&mut self) {
        self.loading_older = false;
    }

    pub fn has_more(&self) -> bool {
        self.more && !self.loading_older
    }

    pub fn draft_kept(&mut self) {
        self.notify(tr("chat-draft-kept"));
    }

    fn notify(&mut self, text: String) {
        self.notify_keeping(text, None);
    }

    fn notify_keeping(&mut self, text: String, kept: Option<String>) {
        let seq = self.notice.as_ref().map_or(1, |(seq, _, _)| seq + 1);
        self.notice = Some((seq, text, kept));
    }

    /// What does not fit goes, oldest first. The bridge is not asked for it
    /// again: a chat this long is read at its end. Nor for what came before
    /// it, which the bridge would send from where its own pages left off,
    /// past what went here.
    fn trim(&mut self) {
        if self.items.len() > self.limit {
            let extra = self.items.len() - self.limit;
            for item in self.items.drain(..extra) {
                self.times.remove(item.id());
                if let Some(row) = self.stand_ins.remove(item.id()) {
                    self.times.remove(&row);
                }
            }
            self.let_go_of_pictures();
            self.more = false;
        }
    }

    pub fn view(&self) -> ChatView {
        let agent = display_name(&self.agent);
        let choosing = self.codex_picker().is_some();
        let (state, state_label) = match (&self.problem, self.state) {
            (Some(_), _) => ("problem", String::new()),
            (None, _) if choosing => ("blocked", tr("right-agents-state-blocked")),
            (None, None) if self.again => ("connecting", tr("chat-reconnecting")),
            // Why it is not connected yet, when the bridge is having the
            // agent take its extension in.
            (None, None) if self.loading.is_some() => {
                let key = match self.loading {
                    Some(LoadWait::Turn) => "chat-loading-after-turn",
                    Some(LoadWait::Field) => "chat-loading-after-field",
                    Some(LoadWait::Screen) => "chat-loading-after-screen",
                    _ => "chat-loading",
                };
                let mut args = FluentArgs::new();
                args.set("agent", agent.clone());
                ("connecting", tr_args(key, &args))
            }
            (None, None) => ("connecting", tr("chat-connecting")),
            // Wait for the first history on this channel. Older bridges can
            // repeat the greeting just to update the title, with no replay.
            (None, Some(_)) if !self.history_loaded => (
                "connecting",
                tr(if self.items.is_empty() { "chat-connecting" } else { "chat-reconnecting" }),
            ),
            (None, Some(AgentState::Working)) => ("working", tr("right-agents-state-working")),
            (None, Some(AgentState::Blocked)) => ("blocked", tr("right-agents-state-blocked")),
            (None, Some(AgentState::Idle)) => ("idle", tr("right-agents-state-idle")),
        };
        let resting = !matches!(self.state, Some(AgentState::Working) | Some(AgentState::Blocked));
        let rows = self.rows(resting);
        // A group's time is its first item's.
        let times = rows
            .iter()
            .filter_map(|row| {
                let id = row_id(row);
                let first = id.strip_prefix("group:").unwrap_or(id);
                self.times.get(first).map(|at| (id.to_string(), *at))
            })
            .collect();
        let writing = rows
            .iter()
            .filter(|row| matches!(row, Row::Text { .. }))
            .map(row_id)
            .filter(|id| self.writing.contains(*id))
            .map(str::to_string)
            .collect();
        let running = match self.items.last() {
            Some(Item::Command {
                command,
                status: Status::Running,
                looks,
                ..
            }) if looks.is_empty() && state == "working" => Some(short_command(command)),
            _ => None,
        };
        let busy_words = if state == "working" || (state == "idle" && self.turn_coming()) {
            busy_words()
        } else {
            Vec::new()
        };
        let busy = match state {
            "working" => Some(match &running {
                Some(command) => {
                    let mut args = FluentArgs::new();
                    args.set("command", command.clone());
                    tr_args("chat-running", &args)
                }
                None => tr("chat-writing"),
            }),
            // On its way again with the conversation on show: said at its
            // end, not only in the bar.
            "connecting" if !rows.is_empty() => Some(state_label.clone()),
            // What was said here is on its way, its turn to come.
            "idle" if self.turn_coming() => Some(tr("chat-writing")),
            _ => None,
        };
        let guessed = self.guessed.then(|| {
            let mut args = FluentArgs::new();
            args.set("agent", agent.clone());
            tr_args("chat-guessed", &args)
        });
        let mut args = FluentArgs::new();
        args.set("agent", agent.clone());
        ChatView {
            title: self.title.clone().unwrap_or_default(),
            state,
            state_label,
            // How long it has worked: said with what it does.
            since: self.since.filter(|_| state == "working"),
            busy,
            busy_words,
            guessed,
            rows,
            more: self.more,
            more_label: tr("chat-more"),
            loading_older: self.loading_older,
            ask: self.problem.is_none().then(|| self.asks.first().map(ask_view)).flatten(),
            problem: self
                .problem
                .as_ref()
                .map(|(need, detail)| problem_view(*need, detail, &self.agent, self.can_load)),
            notice: self.notice.as_ref().map(|(seq, text, kept)| NoticeView {
                seq: *seq,
                text: text.clone(),
                kept: kept.clone(),
            }),
            placeholder: tr_args("chat-placeholder", &args),
            pane: self.pane,
            binding: self.binding.clone(),
            session_key: self.session_key.clone(),
            can_send: self.problem.is_none()
                && !choosing
                && self.binding.as_deref() != Some("")
                && (self.agent != "soul" || (self.binding.is_some() && self.connected())),
            can_stop: self.problem.is_none() && self.state == Some(AgentState::Working),
            can_attach: self.problem.is_none() && !choosing && self.protocol >= 2,
            commands: self.command_views(),
            context: self.context_view(),
            outdated: (self.outdated && self.problem.is_none()).then(|| {
                let mut args = FluentArgs::new();
                args.set("agent", display_name(&self.agent));
                OutdatedView {
                    text: tr_args("chat-outdated", &args),
                    action: ActionView {
                        id: "load",
                        label: tr_args("chat-load", &args),
                    },
                }
            }),
            model: self.model_view(),
            agent,
            times,
            writing,
            tasks: self.tasks_line(),
        }
    }

    fn rows(&self, resting: bool) -> Vec<Row> {
        let mut rows = Vec::new();
        let mut i = 0;
        while i < self.items.len() {
            if is_work(&self.items[i]) {
                let start = i;
                while i < self.items.len() && is_work(&self.items[i]) {
                    i += 1;
                }
                self.work_rows(&self.items[start..i], resting, &mut rows);
                continue;
            }
            if let Some(row) = self.row(&self.items[i], resting) {
                rows.push(row);
            }
            i += 1;
        }
        // Before what is on its way is put after it: a reply still being
        // written is no finished answer for a row the agent has not taken.
        self.mark_answers(&mut rows, resting);
        // What was said here and not taken yet, after all of it.
        for out in &self.outgoing {
            let uncertain = self.agent == "claude" && out.failed.is_some() && !out.retry_only;
            let retry = out.failed.is_some() && (!uncertain || self.history_ready());
            rows.push(Row::User {
                id: out.id.clone(),
                text: out.text.clone(),
                attachments: out
                    .attachments
                    .iter()
                    .map(|sent| AttachmentView {
                        name: sent.name.clone(),
                        image: sent.image,
                        picture: None,
                        path: sent.path.clone(),
                    })
                    .collect(),
                sending: Some(if retry { "failed" } else { "sending" }),
                failed: retry.then(|| tr(if uncertain { "chat-retry" } else { "chat-not-sent" })),
                note: if uncertain { Some(tr("chat-submission-unconfirmed")) }
                    else if out.failed.is_some() { None } else { self.mid_turn_note(&out.id) },
            });
        }
        rows
    }

    /// The active picker whose answer can confirm a conversation.
    pub fn codex_picker(&self) -> Option<&str> {
        let id = self.asks.first()?.id.as_str();
        (self.agent == "codex" && id.starts_with(crate::CODEX_PICK)).then_some(id)
    }

    fn codex_send_blocked(&self) -> bool {
        self.agent == "codex" && (self.problem.is_some() || self.codex_picker().is_some())
    }

    /// The agent can be spoken to now: greeted, and nothing wrong.
    pub fn connected(&self) -> bool {
        self.problem.is_none() && self.state.is_some()
    }

    /// The current channel has delivered the conversation, including an empty one.
    pub fn history_ready(&self) -> bool {
        self.connected() && self.history_loaded
    }

    /// Something said while it works goes into the turn under way. Claude
    /// Code's bridge hands it over once the turn ends instead.
    fn agent_steers(&self) -> bool {
        !matches!(self.agent.as_str(), "claude" | "soul")
    }

    /// `id` is said now: noted as said while the agent worked, if it does.
    fn note_mid_turn(&mut self, id: &str) {
        self.mid_turn.remove(id);
        if self.connected() && matches!(self.state, Some(AgentState::Working | AgentState::Blocked)) {
            let how = if self.agent_steers() { MidTurn::Added } else { MidTurn::Waiting };
            self.mid_turn.insert(id.to_string(), how);
        }
    }

    /// What is said under the row `id` when it was said while the agent
    /// worked.
    fn mid_turn_note(&self, id: &str) -> Option<String> {
        self.mid_turn.get(id).map(|how| match how {
            MidTurn::Added => tr("chat-said-added"),
            MidTurn::Waiting => tr("chat-said-waiting"),
        })
    }

    /// The person said `text`, with `attachments`: on show at once as
    /// sending, until the agent takes it. Its id, for whether it went
    /// (`sent_as`, `not_sent`). Bound Claude commands keep a local original
    /// until acknowledged. Words that only start with a slash (a path) or
    /// a dollar sign are words. Said while the chat is not connected, it is
    /// held, to go once it is (`take_held`).
    pub fn sending(&mut self, text: &str, attachments: &[Attachment]) -> Option<String> {
        let words = text.trim();
        let tracks_commands = self.agent == "claude" && self.binding.is_some() && self.connected();
        if attachments.is_empty() && (words.is_empty() || (!tracks_commands && command_typed(&self.agent, words).is_some())) {
            return None;
        }
        self.sent_count += 1;
        let id = format!("outgoing-{}", self.sent_count);
        self.times.insert(id.clone(), now());
        self.note_mid_turn(&id);
        self.outgoing.push(Outgoing {
            id: id.clone(),
            text: text.to_string(),
            attachments: attachments.to_vec(),
            failed: None,
            retry_only: false,
            held: !self.connected(),
            said_in: None,
        });
        Some(id)
    }

    /// The op that just went to the bridge: what was said as `id`, or
    /// something else (`None`). A refusal that comes next is of it.
    pub fn sent_as(&mut self, id: Option<String>) {
        self.last_sent = id;
    }

    /// What was said and held while the chat was not connected, to go now
    /// that it is, and the bridge has sent its history (which shows what
    /// arrived already): id, words and files. None until then.
    pub fn take_held(&mut self) -> Vec<(String, String, Vec<Attachment>)> {
        if !self.connected() || !self.history_seen {
            return Vec::new();
        }
        self.outgoing
            .iter_mut()
            .filter(|out| out.held && out.failed.is_none())
            .map(|out| {
                out.held = false;
                (out.id.clone(), out.text.clone(), out.attachments.clone())
            })
            .collect()
    }

    /// What was said as `id` could not go out now: held, to go once the
    /// chat is connected again.
    pub fn hold(&mut self, id: &str) {
        if let Some(out) = self.outgoing.iter_mut().find(|out| out.id == id) {
            out.held = true;
        }
    }

    /// What was said as `id` did not go (`why`, in English): marked, to be
    /// sent again.
    pub fn not_sent(&mut self, id: &str, why: &str) {
        if let Some(out) = self.outgoing.iter_mut().find(|out| out.id == id) {
            out.failed = Some(why.to_string());
            out.retry_only = self.agent == "claude";
            out.held = false;
        }
    }

    /// The bridge refused what was said as `id`, just after it went: marked
    /// as not sent -- put back first when a bridge that shows what was said
    /// at once (Claude's) had shown it already.
    fn refused_send(&mut self, id: &str, why: &str) {
        self.taken_at = None;
        if !self.outgoing.iter().any(|out| out.id == id) {
            let Some((item, mut out)) = self.last_taken.take().filter(|(_, out)| out.id == id) else {
                return;
            };
            self.items.retain(|held| held.id() != item);
            self.stand_ins.remove(&item);
            out.held = false;
            self.outgoing.push(out);
        }
        self.not_sent(id, why);
    }

    /// A command typed while the chat is not connected: not sent, and back
    /// in the field to send once it is. A reload it was is not on its way.
    pub fn command_not_sent(&mut self, text: &str) {
        self.reloading = false;
        self.notify_keeping(tr("chat-not-connected"), Some(text.to_string()));
    }

    /// What was said as `id`, to be sent again: its words and files to send
    /// now, or none while the chat is not connected -- it is held then, to
    /// go once it is.
    pub fn resend(&mut self, id: &str) -> Option<(String, Vec<Attachment>)> {
        if self.codex_send_blocked() {
            return None;
        }
        let ready = self.connected() && self.history_seen;
        let out = self.outgoing.iter_mut().find(|out| out.id == id && out.failed.is_some())?;
        // A tap just as the channel drops cannot pre-authorize a duplicate
        // before the new history has had a chance to confirm the original.
        if self.agent == "claude" && !out.retry_only && !ready {
            return None;
        }
        out.failed = None;
        out.retry_only = false;
        out.said_in = None;
        out.held = !ready;
        let again = ready.then(|| (out.text.clone(), out.attachments.clone()));
        // Said again: into the turn under way now, if any.
        self.note_mid_turn(id);
        again
    }

    /// Nothing said here that went out and is still on its way is sure to
    /// have reached the agent: marked, to be sent again -- what did reach
    /// it is taken from the history the channel sends anew. What is held
    /// never left, and still goes once the chat is back.
    fn unsure(&mut self, why: &str) {
        for out in self.outgoing.iter_mut().filter(|out| !out.held) {
            out.failed.get_or_insert_with(|| why.to_string());
        }
    }

    /// The chat stopped, and does not come back by itself: all that is on
    /// its way, held or not, is marked, to be sent again.
    fn give_up(&mut self, why: &str) {
        // Failure stops automatic delivery. Keep held rows distinct from
        // sends that a matching history item could still acknowledge.
        for out in &mut self.outgoing {
            out.failed.get_or_insert_with(|| why.to_string());
        }
        self.last_sent = None;
    }

    /// An item of the person's came (`fresh`: just now, not in history):
    /// what was said here and is it goes from the rows on their way -- the
    /// one with its words; or, for one just come, the oldest on its way with
    /// files, whose words a bridge puts its own way (their paths after them).
    /// What is held never left the phone, and is no item's.
    fn taken(&mut self, item: &Item, fresh: bool) {
        let Item::User { id, text, attachments } = item else {
            return;
        };
        if self.outgoing.is_empty() || self.stand_ins.contains_key(id) || self.evicted_user_ids.contains(id) {
            return;
        }
        // On a live Claude link only the phone's own row can confirm a send.
        // A new link can instead find an uncertain send in the transcript.
        let at = if self.agent == "claude" && self.binding.is_some() {
            self.outgoing.iter().position(|out| {
                if out.held || out.retry_only {
                    return false;
                }
                if id.starts_with("outgoing-") {
                    return out.id == *id;
                }
                out.failed.is_some()
                    && out.said_in.as_ref().map_or(true, |(session, before)| {
                        self.session_key.as_ref() == Some(session) && !before.contains(id)
                    })
                    && out.text.trim() == text.trim()
                    && out.attachments.iter().map(|a| &a.path).eq(attachments.iter().map(|a| &a.path))
            })
        } else {
            let words = uploads_named(text).0;
            self.outgoing.iter().position(|out| !out.held && out.text.trim() == words.trim()).or_else(|| {
                self.outgoing.iter().position(|out| fresh && !out.held && out.failed.is_none() && !out.attachments.is_empty())
            })
        };
        if let Some(at) = at {
            let out = self.outgoing.remove(at);
            self.stand_ins.insert(id.clone(), out.id.clone());
            self.last_taken = Some((id.clone(), out));
            // Taken with nothing under way: the turn it starts is to come
            // (Claude shows what it takes before it begins).
            if fresh && !matches!(self.state, Some(AgentState::Working | AgentState::Blocked)) {
                self.taken_at = Some(now());
            }
        }
    }

    /// Something said here is on its way to the agent, or was taken and the
    /// turn it starts has not begun: not long ago, in either case.
    fn turn_coming(&self) -> bool {
        let recent = |at: u64| now().saturating_sub(at) < TURN_COMING_MOST;
        self.taken_at.is_some_and(recent)
            || self
                .outgoing
                .iter()
                .filter(|out| !out.held && out.failed.is_none())
                .any(|out| self.times.get(&out.id).is_some_and(|&at| recent(at)))
    }

    /// The last reply of each turn finished -- one the person spoke after,
    /// or the last of all once the agent rests -- carries its words to be
    /// copied whole.
    fn mark_answers(&self, rows: &mut [Row], resting: bool) {
        let mut ends = Vec::new();
        for (at, row) in rows.iter().enumerate() {
            if !matches!(row, Row::Text { .. }) {
                continue;
            }
            let next = rows[at + 1..].iter().find(|row| !matches!(row, Row::Note { .. }));
            if matches!(next, Some(Row::User { .. })) || (next.is_none() && resting) {
                ends.push(at);
            }
        }
        for at in ends {
            if let Row::Text { id, copy, .. } = &mut rows[at] {
                *copy = self.items.iter().rev().find_map(|item| match item {
                    Item::Text { id: held, text } if held == id => Some(text.clone()),
                    _ => None,
                });
            }
        }
    }

    /// How fast the model wrote in the last turn (`Ev::Worked`), in output
    /// tokens a second: none where that turn did not say, not an older
    /// turn's.
    fn last_speed(&self) -> Option<u32> {
        let worked = self.items.iter().rev().find_map(|item| match item {
            Item::Note {
                note: NoteKind::Worked,
                text,
                ..
            } => Some(text),
            _ => None,
        })?;
        worked.split_whitespace().nth(1)?.parse().ok()
    }

    /// The ring and its sheet, once the agent has said how full it is.
    fn context_view(&self) -> Option<ContextView> {
        let context = self.context.as_ref()?;
        let window = context.window.filter(|&w| w > 0);
        let fill = context.used.zip(window).map(|(used, window)| (used as f32 / window as f32).clamp(0.0, 1.0));
        let level = match fill {
            Some(f) if f >= 0.95 => "full",
            Some(f) if f >= 0.8 => "high",
            _ => "ok",
        };
        let mut parts: Vec<_> = context.parts.iter().filter(|part| part.tokens > 0).copied().collect();
        parts.sort_by_key(|part| std::cmp::Reverse(part.tokens));
        let whole = window.or(context.used).unwrap_or_else(|| parts.iter().map(|p| p.tokens).sum()).max(1);
        let part = |kind: &'static str, label: String, tokens: u64| {
            let share = (tokens as f32 / whole as f32).clamp(0.0, 1.0);
            PartView {
                kind,
                label,
                amount: token_count(tokens),
                share,
                percent: percent_of(share),
            }
        };
        let mut views: Vec<_> = parts.iter().map(|p| part(part_kind(p.kind), tr(part_label(p.kind)), p.tokens)).collect();
        if let (Some(used), Some(window)) = (context.used, window) {
            if window > used {
                views.push(part("free", tr("chat-context-free"), window - used));
            }
        }
        let amount = match (context.used, window) {
            (Some(used), Some(window)) => {
                let mut args = FluentArgs::new();
                args.set("used", token_count(used));
                args.set("window", token_count(window));
                tr_args("chat-context-amount", &args)
            }
            (Some(used), None) => {
                let mut args = FluentArgs::new();
                args.set("used", token_count(used));
                tr_args("chat-context-amount-alone", &args)
            }
            _ => tr("chat-context-unknown"),
        };
        let compacts_at = context.compacts_at.zip(window).map(|(at, window)| {
            let mut args = FluentArgs::new();
            args.set("percent", percent_of(at as f32 / window as f32));
            tr_args("chat-context-compacts-at", &args)
        });
        let note = (context.used.is_some() && !parts.is_empty()).then(|| tr("chat-context-estimated"));
        let totals = &context.totals;
        let mut stats = Vec::new();
        let mut stat = |key: &str, value: Option<String>| {
            if let Some(value) = value {
                stats.push(StatView { label: tr(key), value });
            }
        };
        // What an agent leaves at nothing (a model that does not count,
        // a cache never used) is not said.
        let some = |n: Option<u64>| n.filter(|&n| n > 0).map(token_count);
        stat("chat-context-input", some(totals.input));
        stat("chat-context-output", some(totals.output));
        stat("chat-context-cache-read", some(totals.cache_read));
        stat("chat-context-cache-write", some(totals.cache_write));
        stat("chat-context-cache-share", totals.cache_share().map(percent_of));
        stat(
            "chat-context-speed",
            self.last_speed().map(|speed| {
                let mut args = FluentArgs::new();
                args.set("speed", speed);
                tr_args("chat-context-speed-value", &args)
            }),
        );
        stat("chat-context-reasoning", some(totals.reasoning));
        stat("chat-context-cost", totals.cost.filter(|c| *c > 0.0).map(dollars));
        let limits = context.limits.iter().map(limit_view).collect();
        let compact = (self.problem.is_none() && self.commands.iter().any(|c| c.name == "/compact")).then(|| tr("chat-context-compact"));
        Some(ContextView {
            fill,
            level,
            percent: fill.map_or_else(|| "–".to_string(), percent_of),
            heading: tr("chat-context-heading"),
            amount,
            parts: views,
            breakdown: tr("chat-context-breakdown"),
            compacts_at,
            note,
            totals_heading: tr("chat-context-totals"),
            totals: stats,
            limits_heading: tr("chat-context-limits"),
            limits,
            compact,
        })
    }

    /// What the field offers on `/`, by group: the skills, the commands
    /// (the model menu first, when there is one), then the prompts --
    /// each group in the agent's own order.
    fn command_views(&self) -> Vec<CommandView> {
        let view = |command: &CommandInfo, kind: &'static str| CommandView {
            name: command.name.clone(),
            description: command.description.clone(),
            args: command.args.clone(),
            here: None,
            kind,
            group: String::new(),
        };
        let mut skills = Vec::new();
        let mut commands = Vec::new();
        let mut prompts = Vec::new();
        if self.models.as_ref().is_some_and(|(current, _, _)| current.is_some()) {
            commands.push(CommandView {
                name: "/model".into(),
                description: tr("chat-command-model"),
                args: None,
                here: Some("model"),
                kind: "command",
                group: String::new(),
            });
        }
        // Each name once: the lists key their rows by it.
        let mut seen = HashSet::new();
        for command in self.commands.iter().filter(|command| command.name != "/model" && seen.insert(command.name.as_str())) {
            match command_kind(command) {
                CommandKind::Skill => skills.push(view(command, "skill")),
                CommandKind::Prompt => prompts.push(view(command, "prompt")),
                CommandKind::Command | CommandKind::Other => commands.push(view(command, "command")),
            }
        }
        let mut views = Vec::new();
        for (mut group, key) in [(skills, "chat-commands-skills"), (commands, "chat-commands-commands"), (prompts, "chat-commands-prompts")] {
            let heading = tr(key);
            for view in &mut group {
                view.group = heading.clone();
            }
            views.append(&mut group);
        }
        views
    }

    /// Use the same visible text in the outgoing row, a retry and the
    /// prompt. An attachment alone would start with a Unix path, which
    /// Claude Code treats as a slash command.
    pub fn prepare_send(&mut self, text: String, attachments: &[Attachment]) -> Option<String> {
        if self.codex_send_blocked() {
            self.draft_kept();
            return None;
        }
        if attachments.is_empty() {
            return self.may_send(&text).then_some(text);
        }
        if self.agent == "claude" && text.trim().is_empty() {
            return Some(tr("chat-claude-attachments"));
        }
        Some(text)
    }

    /// Whether `text` may go to the agent. A command it does not take
    /// (`/goal`, which only its terminal knows) would reach the model as
    /// words: it is refused here, said why, given back to the field, and
    /// false. Except for Claude, sending it again sends it as words. Its reload command
    /// is kept in mind, to tell when the agent has taken it.
    pub fn may_send(&mut self, text: &str) -> bool {
        let again = self.refused.take().is_some_and(|refused| refused == text);
        let Some(name) = command_typed(&self.agent, text) else {
            return true;
        };
        // The agent has not said what it takes (an older bridge).
        if !self.commands.is_empty() && !self.takes(name) {
            let mut args = FluentArgs::new();
            args.set("command", name.to_string());
            if self.agent == "claude" {
                self.notify_keeping(tr_args("chat-claude-command", &args), Some(text.to_string()));
                return false;
            }
            if !again {
                args.set("agent", display_name(&self.agent));
                self.notify_keeping(tr_args("chat-command-terminal", &args), Some(text.to_string()));
                self.refused = Some(text.to_string());
                return false;
            }
        }
        if name == crate::reload_command(&self.agent) {
            self.reload_sent();
        }
        true
    }

    /// Whether the agent's bridge runs the command `name`: one it listed,
    /// or one it takes as typed without listing it. As they match them:
    /// in the case they are listed in.
    fn takes(&self, name: &str) -> bool {
        let unlisted: &[&str] = match self.agent.as_str() {
            "pi" | "omp" => &["/model", "/thinking"],
            "opencode" => &["/model", "/summarize"],
            _ => &["/model"],
        };
        self.commands.iter().any(|command| command.name == name) || unlisted.contains(&name)
    }

    /// The agent was asked to take its extension in anew: its next greeting
    /// is told as that done.
    pub fn reload_sent(&mut self) {
        self.reloading = true;
    }

    /// The model button and what it opens on, once the agent has said.
    fn model_view(&self) -> Option<ModelView> {
        let (current, effort, models) = self.models.as_ref()?;
        let current = current.as_deref()?;
        let known = models.iter().find(|model| model.id == current);
        let name = |model: &ModelChoice| if model.name.is_empty() { model.id.clone() } else { model.name.clone() };
        let mut label = match (known, effort) {
            (Some(model), Some(effort)) if !model.efforts.is_empty() => format!("{} · {}", name(model), effort_word(effort)),
            (Some(model), _) => name(model),
            (None, _) => current.to_string(),
        };
        if let Some(mode) = &self.mode {
            label = format!("{label} · {}", mode_word(mode));
        }
        let mut options: Vec<ModelOptionView> = models
            .iter()
            .map(|model| {
                let using = model.id == current;
                ModelOptionView {
                    id: model.id.clone(),
                    label: name(model),
                    description: model.description.clone(),
                    current: using,
                    efforts: model
                        .efforts
                        .iter()
                        .map(|word| OptionView {
                            id: word.clone(),
                            label: effort_word(word),
                            current: using && effort.as_deref() == Some(word.as_str()),
                        })
                        .collect(),
                }
            })
            .collect();
        if known.is_none() {
            options.insert(
                0,
                ModelOptionView {
                    id: current.to_string(),
                    label: current.to_string(),
                    description: String::new(),
                    current: true,
                    efforts: Vec::new(),
                },
            );
        }
        Some(ModelView {
            label,
            models_heading: tr("chat-model"),
            models: options,
            efforts_heading: tr("chat-effort"),
        })
    }

    /// What the agent did between two things said: a fold each (looks at
    /// files folded together), or, when it did two things or more, one
    /// line for them all that opens on them.
    fn work_rows(&self, items: &[Item], resting: bool, rows: &mut Vec<Row>) {
        let looks_only = |item: &Item| matches!(item, Item::Command { looks, .. } if !looks.is_empty());
        let mut folds = Vec::new();
        let mut done = 0;
        let mut i = 0;
        while i < items.len() {
            if looks_only(&items[i]) {
                let start = i;
                while i < items.len() && looks_only(&items[i]) {
                    i += 1;
                }
                folds.push(self.looks_row(&items[start..i], resting));
                done += 1;
                continue;
            }
            if !matches!(items[i], Item::Thinking { .. }) {
                done += 1;
            }
            if let Some(row) = self.row(&items[i], resting) {
                folds.push(row);
            }
            i += 1;
        }
        // A run of work is one row however it grows: a fold alone, or one
        // line for all it holds. (Folds that turned into a group as more
        // came made the chat shrink and grow while the agent worked.)
        // A prepend can rename this row when tools from adjacent pages join.
        // The previous item identifies it even when the group is closed.
        let earlier_item = self
            .earlier_item
            .as_ref()
            .filter(|id| items.iter().any(|item| item.id() == id.as_str()))
            .cloned();
        if folds.len() < 2 {
            if let Some(Row::Fold {
                earlier_item: former,
                ..
            }) = folds.first_mut()
            {
                *former = earlier_item;
            }
            rows.extend(folds);
            return;
        }
        let id = format!("group:{}", items[0].id());
        // A fold the person opened before more came to make a group of it
        // stays in view: the group is open with it.
        let open = self.open.contains(&id) || folds.iter().any(|row| matches!(row, Row::Fold { open: true, .. }));
        let tally = Tally::of(items);
        let running = items.iter().any(|item| match item {
            Item::Command { status, .. } | Item::Edit { status, .. } | Item::Tool { status, .. } => *status == Status::Running,
            _ => false,
        });
        // One thing done, with its thinking: that thing's own line.
        let single = (done <= 1)
            .then(|| {
                folds
                    .iter()
                    .rev()
                    .find(|row| matches!(row, Row::Fold { icon, .. } if *icon != "think" || done == 0))
            })
            .flatten();
        let group_badge = || {
            (tally.failed > 0).then(|| {
                let mut args = FluentArgs::new();
                args.set("count", tally.failed as i64);
                tr_args("chat-group-failed", &args)
            })
        };
        let group_state = if running { state_word(Status::Running, resting) } else { "done" };
        // That thing's own: its look, how it ended, what it changed.
        let (icon, label, state, badge, added, removed) = match single {
            Some(Row::Fold {
                icon,
                label,
                state,
                badge,
                added,
                removed,
                ..
            }) => (*icon, label.clone(), *state, badge.clone(), *added, *removed),
            _ => (tally.icon(), tally.label(), group_state, group_badge(), None, None),
        };
        rows.push(Row::Group {
            earlier_item,
            icon,
            label,
            state,
            badge,
            added,
            removed,
            open,
            rows: if open { folds } else { Vec::new() },
            pictures: if open { Vec::new() } else { self.pictures_of(items) },
            id,
        });
    }

    fn fold(&self, id: &str, icon: &'static str, label: String, status: Status, resting: bool, more: Shown) -> Row {
        let open = self.open.contains(id);
        Row::Fold {
            id: id.to_string(),
            earlier_item: None,
            icon,
            label,
            state: state_word(status, resting),
            badge: more.badge,
            added: None,
            removed: None,
            open,
            can_open: more.can_open,
            body: more.body,
            pictures: Vec::new(),
        }
    }

    fn row(&self, item: &Item, resting: bool) -> Option<Row> {
        Some(match item {
            Item::User { id, text, attachments } => {
                let (text, files) = uploads_named(text);
                let mut shown: Vec<AttachmentView> = attachments
                    .iter()
                    .enumerate()
                    .map(|(n, sent): (usize, &Attachment)| {
                        let key = format!("{id}#{n}");
                        AttachmentView {
                            name: attachment_label(&sent.name, sent.path.as_deref()).to_string(),
                            image: sent.image,
                            picture: self.pictures.contains_key(&key).then_some(key),
                            path: sent.path.clone(),
                        }
                    })
                    .collect();
                shown.extend(files);
                // Where it stands for something said here, the row that was
                // shown for that.
                let id = self.stand_ins.get(id).cloned().unwrap_or_else(|| id.clone());
                Row::User {
                    note: self.mid_turn_note(&id),
                    id,
                    text,
                    attachments: shown,
                    sending: None,
                    failed: None,
                }
            }
            Item::Text { id, text } => Row::Text {
                id: id.clone(),
                blocks: blocks(text),
                copy: None,
            },
            Item::Thinking { id, text } => self.fold(
                id,
                "think",
                tr("chat-thought"),
                Status::Done,
                resting,
                self.shown(id, || FoldBody::Text { blocks: blocks(text) }),
            ),
            Item::Command {
                id,
                command,
                status,
                output,
                exit,
                pictures,
                ..
            } => {
                let mut args = FluentArgs::new();
                args.set("command", short_command(command));
                let badge = match (status, exit) {
                    (Status::Failed, Some(code)) => {
                        let mut args = FluentArgs::new();
                        args.set("code", i64::from(*code));
                        Some(tr_args("chat-exit", &args))
                    }
                    (Status::Declined, _) => Some(tr("chat-declined")),
                    _ => None,
                };
                // Not yet "ran" while it runs, or waits to be let run; turned
                // down, it never did: the command alone, beside its badge.
                let label = match status {
                    Status::Declined => short_command(command),
                    Status::Running if !resting => tr_args("chat-running", &args),
                    _ => tr_args("chat-ran", &args),
                };
                let shown = Shown {
                    badge,
                    ..self.shown(id, || {
                        let mut text = format!("$ {command}");
                        let shown = last_lines(output, OUTPUT_LINES);
                        if !shown.is_empty() {
                            text.push('\n');
                            text.push_str(&shown);
                        }
                        FoldBody::Output { text }
                    })
                };
                let mut row = self.fold(id, "run", label, *status, resting, shown);
                if let Row::Fold { pictures: shown, .. } = &mut row {
                    *shown = self.picture_views(id, pictures);
                }
                row
            }
            Item::Edit { id, status, files } => {
                // Not yet "edited" while it edits, or waits to be let edit.
                let going = *status == Status::Running && !resting;
                let label = match files.as_slice() {
                    // Turned down: the file alone, beside its badge.
                    [one] if *status == Status::Declined => file_name(&one.path),
                    [one] => {
                        let mut args = FluentArgs::new();
                        args.set("file", file_name(&one.path));
                        let key = match status {
                            _ if going => "chat-editing",
                            // It did not come about: not "edited".
                            Status::Failed => "chat-edit-failed",
                            _ => "chat-edited",
                        };
                        tr_args(key, &args)
                    }
                    many => {
                        let mut args = FluentArgs::new();
                        args.set("count", many.len() as i64);
                        let key = match status {
                            _ if going => "chat-editing-files",
                            Status::Failed => "chat-edit-failed-files",
                            _ => "chat-edited-files",
                        };
                        tr_args(key, &args)
                    }
                };
                let badge = (*status == Status::Declined).then(|| tr("chat-declined"));
                let shown = Shown {
                    badge,
                    ..self.shown(id, || FoldBody::Diff {
                        files: diff_files(files),
                    })
                };
                let mut row = self.fold(id, "edit", label, *status, resting, shown);
                if let Row::Fold { added, removed, .. } = &mut row {
                    *added = Some(files.iter().map(|f| f.added).sum());
                    *removed = Some(files.iter().map(|f| f.removed).sum());
                }
                row
            }
            Item::Tool {
                id,
                name,
                detail,
                status,
                pictures,
            } => {
                // Where its first line names it, what is under that is
                // what opens.
                let (first, rest) = match detail.split_once('\n') {
                    Some((first, rest)) => (first.trim(), rest.trim()),
                    None => (detail.trim(), ""),
                };
                let (label, body) = match name.as_str() {
                    "web_search" => {
                        let mut args = FluentArgs::new();
                        args.set("query", detail.clone());
                        (tr_args("chat-searched-web", &args), "")
                    }
                    "web_fetch" => {
                        let mut args = FluentArgs::new();
                        args.set("url", first.to_string());
                        (tr_args("chat-fetched", &args), rest)
                    }
                    "view_image" => (tr("chat-viewed-image"), detail.as_str()),
                    "agent" => (tr("chat-sub-agent"), detail.as_str()),
                    // A sub-agent's report: the line it came as, over it.
                    "agent_report" => (first.to_string(), rest),
                    _ => {
                        let mut args = FluentArgs::new();
                        args.set("tool", name.clone());
                        (tr_args("chat-used", &args), detail.as_str())
                    }
                };
                let shown = if !body.is_empty() {
                    self.shown(id, || FoldBody::Output {
                        text: body.replace("\r\n", "\n"),
                    })
                } else {
                    Shown {
                        badge: None,
                        can_open: false,
                        body: None,
                    }
                };
                let mut row = self.fold(id, "tool", label, *status, resting, shown);
                if let Row::Fold { pictures: shown, .. } = &mut row {
                    *shown = self.picture_views(id, pictures);
                }
                row
            }
            Item::Note { id, note, text } => {
                let across = |text: String| Row::Note {
                    id: id.clone(),
                    text,
                    aside: false,
                    done: None,
                };
                match note {
                    NoteKind::Compacted => across(tr("chat-note-compacted")),
                    NoteKind::Interrupted => across(tr("chat-note-interrupted")),
                    // One of several lines -- a report -- folds under its
                    // first, which says what it is; the rest opens, as the
                    // markdown it is.
                    NoteKind::Notice => match text.trim().split_once('\n') {
                        Some((first, rest)) if !rest.trim().is_empty() => self.fold(
                            id,
                            "note",
                            note_label(first),
                            Status::Done,
                            resting,
                            self.shown(id, || FoldBody::Text {
                                blocks: blocks(rest.trim()),
                            }),
                        ),
                        _ => across(text.trim().to_string()),
                    },
                    NoteKind::Retrying => {
                        // "try tries", and on a line of its own what failed.
                        let (tries, why) = text.split_once('\n').unwrap_or((text.as_str(), ""));
                        let mut tries = tries.split_whitespace().map(|n| n.parse::<u32>().ok());
                        let (Some(Some(attempt)), Some(Some(max))) = (tries.next(), tries.next())
                        else {
                            return None;
                        };
                        let mut args = FluentArgs::new();
                        args.set("attempt", attempt);
                        args.set("max", max);
                        let why = why.trim();
                        across(if why.is_empty() {
                            tr_args("chat-note-retrying-alone", &args)
                        } else {
                            args.set("why", why.to_string());
                            tr_args("chat-note-retrying", &args)
                        })
                    }
                    NoteKind::Compacting => across(tr("chat-note-compacting")),
                    NoteKind::Failed => {
                        let mut args = FluentArgs::new();
                        args.set("why", text.clone());
                        across(tr_args("chat-note-failed", &args))
                    }
                    NoteKind::Worked => {
                        // "seconds", or "seconds speed" (`Ev::Worked`).
                        let mut said = text.split_whitespace();
                        // A turn quicker than this is not worth a line.
                        let seconds = said.next()?.parse::<u64>().ok().filter(|&s| s >= WORKED_SAID)?;
                        let speed = said.next().and_then(|speed| speed.parse::<u32>().ok());
                        let mut args = FluentArgs::new();
                        args.set("time", duration_words(seconds));
                        let words = match speed {
                            Some(speed) => {
                                args.set("speed", speed);
                                tr_args("chat-note-worked-speed", &args)
                            }
                            None => tr_args("chat-note-worked", &args),
                        };
                        Row::Note {
                            id: id.clone(),
                            text: words,
                            aside: true,
                            done: self.done_at(id, seconds),
                        }
                    }
                    NoteKind::Other => return None,
                }
            }
        })
    }

    /// When the turn whose note is `id`, `seconds` long, was done: from
    /// when it was asked (the person's words before it), as long as that
    /// falls between its last reply and what came next; else when its
    /// last reply came (words sent while it worked would put it late).
    fn done_at(&self, id: &str, seconds: u64) -> Option<u64> {
        let at = self.items.iter().position(|item| item.id() == id)?;
        let last = at.checked_sub(1).and_then(|before| self.times.get(self.items[before].id())).copied();
        let next = self.items[at + 1..]
            .iter()
            .find_map(|item| self.times.get(item.id()))
            .copied()
            .unwrap_or_else(now);
        let asked = self.items[..at]
            .iter()
            .rev()
            .find(|item| matches!(item, Item::User { .. }))
            .and_then(|item| self.times.get(item.id()));
        let reckoned = asked.and_then(|asked| asked.checked_add(seconds));
        match (reckoned, last) {
            (Some(done), Some(last)) if done >= last && done <= next => Some(done),
            (Some(done), None) if done <= next => Some(done),
            (_, last) => last,
        }
    }

    /// Runs that only looked at things, as one line: "Looked at 3 files".
    fn looks_row(&self, items: &[Item], resting: bool) -> Row {
        let mut files: Vec<&str> = Vec::new();
        let mut searches = 0i64;
        let mut lines = Vec::new();
        // The file each line opens: one read, not a folder or a search.
        let mut paths = Vec::new();
        let mut status = Status::Done;
        for item in items {
            let Item::Command {
                looks, status: s, ..
            } = item
            else {
                continue;
            };
            if *s == Status::Running {
                status = Status::Running;
            }
            for Look { kind, target, path } in looks {
                match kind {
                    LookKind::Read | LookKind::List => {
                        if !files.contains(&target.as_str()) {
                            files.push(target);
                        }
                        lines.push(if *kind == LookKind::List {
                            format!("{target}/")
                        } else {
                            target.clone()
                        });
                        paths.push(if *kind == LookKind::Read { path.clone().unwrap_or_else(|| target.clone()) } else { String::new() });
                    }
                    LookKind::Search => {
                        searches += 1;
                        lines.push(format!("“{target}”"));
                        paths.push(String::new());
                    }
                }
            }
        }
        let mut args = FluentArgs::new();
        args.set("files", files.len() as i64);
        args.set("searches", searches);
        let label = match (files.len(), searches) {
            (_, 0) => tr_args("chat-looked", &args),
            (0, _) => tr_args("chat-searched", &args),
            _ => tr_args("chat-looked-searched", &args),
        };
        let id = items.first().map(Item::id).unwrap_or_default();
        if paths.iter().all(String::is_empty) {
            paths.clear();
        }
        let mut row = self.fold(id, "look", label, status, resting, self.shown(id, || FoldBody::List { lines, paths }));
        if let Row::Fold { pictures, .. } = &mut row {
            *pictures = self.pictures_of(items);
        }
        row
    }

    /// What a fold shows, made only while it is open.
    fn shown(&self, id: &str, body: impl FnOnce() -> FoldBody) -> Shown {
        Shown {
            badge: None,
            can_open: true,
            body: self.open.contains(id).then(body),
        }
    }
}

impl Chat {
    /// Counts the changes to the work beside the conversation: what
    /// [`TasksLine::revision`] says, there or not.
    pub fn tasks_revision(&self) -> u64 {
        self.tasks_revision
    }

    /// The line that opens the work beside the conversation: none while
    /// the agent told of none, and of no Dreamer.
    pub fn tasks_line(&self) -> Option<TasksLine> {
        let dreaming = self
            .dreamer
            .as_ref()
            .is_some_and(|dreamer| dreamer.running_since.is_some());
        if self.tasks.is_empty() {
            let dreamer = self.dreamer.as_ref()?;
            let key = if dreaming {
                "tasks-line-dreamer-looking"
            } else if dreamer.done_for_today {
                "tasks-line-dreamer-done"
            } else {
                "tasks-line-dreamer-resting"
            };
            return Some(TasksLine {
                label: tr(key),
                running: usize::from(dreaming),
                revision: self.tasks_revision,
            });
        }
        let running = self.tasks.iter().filter(|run| run.is_running()).count();
        let paused = self.tasks.iter().filter(|run| !run.is_final()).count() - running;
        let mut args = FluentArgs::new();
        let key = if running > 0 {
            // The Dreamer looking around counts among what runs.
            args.set("count", (running + usize::from(dreaming)) as i64);
            "tasks-line-running"
        } else if dreaming {
            "tasks-line-dreamer-looking"
        } else if paused > 0 {
            args.set("count", paused as i64);
            "tasks-line-paused"
        } else {
            args.set("count", self.tasks.len() as i64);
            "tasks-line-finished"
        };
        Some(TasksLine {
            label: tr_args(key, &args),
            running: running + usize::from(dreaming),
            revision: self.tasks_revision,
        })
    }

    /// The work beside the conversation, as its sheet shows it now.
    pub fn tasks_view(&self) -> TasksView {
        self.tasks_view_at(now_ms())
    }

    /// The agent of `index` in run `run_id`, as its own page shows it: none
    /// when there is no such agent (any more).
    pub fn task_agent_page(&self, run_id: &str, index: usize) -> Option<TaskAgentPage> {
        self.task_agent_page_at(run_id, index, now_ms())
    }

    fn task_agent_page_at(&self, run_id: &str, index: usize, now: i64) -> Option<TaskAgentPage> {
        let run = self.tasks.iter().find(|run| run.run_id == run_id)?;
        let agent = run.agents.iter().find(|agent| agent.index == index)?;
        Some(TaskAgentPage {
            agent: task_agent_view(agent, run.is_final(), now, true),
            live: run.is_running() && agent.status == "running",
        })
    }

    fn tasks_view_at(&self, now: i64) -> TasksView {
        let (mut running, mut finished): (Vec<&TaskRun>, Vec<&TaskRun>) =
            self.tasks.iter().partition(|run| !run.is_final());
        running.sort_by_key(|run| std::cmp::Reverse(run.started_at_ms));
        finished.sort_by_key(|run| std::cmp::Reverse(run.finished_at_ms.unwrap_or(run.started_at_ms)));
        let mut groups = Vec::new();
        // The Live Agent's Dreamer first: it is there all day.
        if let Some(dreamer) = &self.dreamer {
            groups.push(TaskGroupView {
                id: "dreamer",
                label: tr("tasks-live-agent"),
                open: true,
                runs: vec![dreamer_view(dreamer, now)],
            });
        }
        if !running.is_empty() {
            groups.push(TaskGroupView {
                id: "running",
                label: tr("tasks-running"),
                open: true,
                runs: running.iter().map(|run| task_run_view(run, now)).collect(),
            });
        }
        if !finished.is_empty() {
            let mut args = FluentArgs::new();
            args.set("count", finished.len() as i64);
            groups.push(TaskGroupView {
                id: "finished",
                label: tr_args("tasks-finished", &args),
                open: running.is_empty(),
                runs: finished.iter().map(|run| task_run_view(run, now)).collect(),
            });
        }
        // A Dreamer's time to its next run counts down as its run's time
        // counts up.
        let dreamer_counts = self
            .dreamer
            .as_ref()
            .is_some_and(|dreamer| dreamer.running_since.is_some() || dreamer.next_at.is_some());
        TasksView {
            title: tr("tasks-title"),
            live: running.iter().any(|run| run.is_running()) || dreamer_counts,
            groups,
            empty: tr("tasks-empty"),
            phases_heading: tr("tasks-phases"),
            agent_heading: tr("tasks-agent"),
            tokens_heading: tr("tasks-tokens-heading"),
            time_heading: tr("tasks-time"),
            result_heading: tr("tasks-result"),
            error_heading: tr("tasks-error"),
            revision: self.tasks_revision,
        }
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

/// A run or an agent's status, as said; one this does not know, as the
/// agent said it.
fn task_state_label(status: &str) -> String {
    match status {
        "waiting" | "running" | "paused" | "completed" | "failed" | "skipped" | "stopped" => {
            tr(&format!("tasks-state-{status}"))
        }
        other => other.to_string(),
    }
}

/// From `start` to `end` (unix milliseconds), as said: "18m 43s".
fn task_time(start: Option<i64>, end: Option<i64>) -> String {
    match (start, end) {
        (Some(start), Some(end)) if start > 0 => duration_words(((end - start).max(0) / 1000) as u64),
        _ => String::new(),
    }
}

/// Soul's Dreamer as a card of the sheet, at `now` (unix milliseconds):
/// its model, where a run's kind goes; looking around for so long, or when
/// it looks next; how its last run went, where a run's agents go.
fn dreamer_view(dreamer: &Dreamer, now: i64) -> TaskRunView {
    let now_secs = now / 1000;
    let (state, state_label, elapsed) = match dreamer.running_since {
        Some(since) => (
            "running",
            tr("tasks-state-running"),
            task_time(Some(since.saturating_mul(1000)), Some(now)),
        ),
        None => {
            let label = match dreamer.next_at.map(|at| at.saturating_sub(now_secs)) {
                Some(wait) if wait >= 60 => {
                    let mut args = FluentArgs::new();
                    args.set("time", duration_words(wait as u64));
                    tr_args("tasks-dreamer-next", &args)
                }
                _ if dreamer.done_for_today => tr("tasks-dreamer-done"),
                _ => tr("tasks-dreamer-soon"),
            };
            ("waiting", label, String::new())
        }
    };
    let last = match dreamer.last.as_deref() {
        None => tr("tasks-dreamer-no-run"),
        Some(word) => {
            let word = match word {
                "quiet" | "reported" | "failed" | "stopped" => tr(&format!("tasks-dreamer-{word}")),
                other => other.to_string(),
            };
            let mut args = FluentArgs::new();
            args.set("outcome", word);
            tr_args("tasks-dreamer-last", &args)
        }
    };
    TaskRunView {
        id: "dreamer".into(),
        name: tr("tasks-dreamer"),
        state: state.into(),
        state_label,
        kind: dreamer.model.clone(),
        elapsed,
        agents: last,
        tokens: None,
        description: String::new(),
        result: None,
        error: None,
        phases: Vec::new(),
    }
}

fn task_run_view(run: &TaskRun, now: i64) -> TaskRunView {
    let ended = run.is_final();
    let tokens: u64 = run.agents.iter().filter_map(|agent| agent.tokens).sum();
    let mut args = FluentArgs::new();
    args.set("count", run.agents.len() as i64);
    let agents = tr_args("tasks-agents", &args);
    let tokens = (tokens > 0).then(|| {
        let mut args = FluentArgs::new();
        args.set("tokens", token_count(tokens));
        tr_args("tasks-tokens", &args)
    });
    // The phases in the run's order, then any agent filed under none.
    let mut phases: Vec<(String, String, Option<String>, Vec<&TaskAgent>)> = run
        .phases
        .iter()
        .enumerate()
        .map(|(at, phase)| (at.to_string(), phase.title.clone(), phase.detail.clone(), Vec::new()))
        .collect();
    let mut unfiled = Vec::new();
    for agent in &run.agents {
        match phases.iter_mut().find(|(_, title, _, _)| agent.phase.as_deref() == Some(title.as_str())) {
            Some((_, _, _, agents)) => agents.push(agent),
            None => unfiled.push(agent),
        }
    }
    if !unfiled.is_empty() {
        let title = if phases.is_empty() { tr("tasks-agents-heading") } else { tr("tasks-other-agents") };
        phases.push(("other".into(), title, None, unfiled));
    }
    let end = run.finished_at_ms.or((!ended).then_some(now));
    TaskRunView {
        id: run.run_id.clone(),
        name: run.name.clone(),
        state: run.status.clone(),
        state_label: task_state_label(&run.status),
        kind: tr("tasks-kind-workflow"),
        elapsed: task_time(Some(run.started_at_ms), end),
        agents,
        tokens,
        description: run.description.clone(),
        result: run.result_preview.clone().filter(|text| !text.trim().is_empty()),
        error: run.error.clone().filter(|text| !text.trim().is_empty()),
        phases: phases
            .into_iter()
            .map(|(id, title, detail, agents)| TaskPhaseView {
                id,
                title,
                detail,
                count: format!(
                    "{}/{}",
                    agents.iter().filter(|agent| !agent.is_active()).count(),
                    agents.len()
                ),
                open: !agents.is_empty(),
                cells: agents.iter().map(|agent| agent.status.clone()).collect(),
                agents: agents.iter().map(|agent| task_agent_view(agent, ended, now, false)).collect(),
            })
            .collect(),
    }
}

/// `agent` as a row of the sheet's list, or `whole`, as its own page shows
/// it.
fn task_agent_view(agent: &TaskAgent, run_ended: bool, now: i64, whole: bool) -> TaskAgentView {
    let end = agent.finished_at_ms.or((agent.status == "running" && !run_ended).then_some(now));
    let mut view = TaskAgentView {
        index: agent.index,
        label: agent.label.clone(),
        state: agent.status.clone(),
        state_label: task_state_label(&agent.status),
        tokens: agent.tokens.filter(|n| *n > 0).map(token_count).unwrap_or_default(),
        time: task_time(agent.started_at_ms, end),
        facts: Vec::new(),
        result: None,
        error: None,
    };
    if !whole {
        return view;
    }
    let mut facts = Vec::new();
    if let Some(model) = &agent.model {
        facts.push(StatView { label: tr("tasks-model"), value: model.clone() });
    }
    if agent.attempt > 1 {
        facts.push(StatView { label: tr("tasks-try"), value: agent.attempt.to_string() });
    }
    if agent.tool_calls > 0 {
        facts.push(StatView { label: tr("tasks-tool-calls"), value: agent.tool_calls.to_string() });
    }
    if agent.cached {
        facts.push(StatView { label: tr("tasks-cached"), value: String::new() });
    }
    view.facts = facts;
    view.result = agent.result_preview.clone().filter(|text| !text.trim().is_empty());
    view.error = agent.error.clone().filter(|text| !text.trim().is_empty());
    view
}

/// How hard a model thinks, in the app's words: the agents' own (`low`,
/// `xhigh`), each worded; one not known as it is.
fn effort_word(word: &str) -> String {
    match word {
        "none" | "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra" => tr(&format!("chat-effort-{word}")),
        other => other.to_string(),
    }
}

/// A permission mode as the client says it: Claude Code's words for them.
fn mode_word(mode: &str) -> String {
    match mode {
        "default" => tr("chat-mode-default"),
        "acceptEdits" => tr("chat-mode-accept-edits"),
        "plan" => tr("chat-mode-plan"),
        "auto" => tr("chat-mode-auto"),
        "bypassPermissions" => tr("chat-mode-bypass"),
        "dontAsk" => tr("chat-mode-dont-ask"),
        other => other.to_string(),
    }
}

/// A bridge can recreate a user's attachment from just its path. Keep
/// the upload ID in that path, but show the original name on the card.
fn attachment_label<'a>(name: &'a str, path: Option<&str>) -> &'a str {
    let Some((id, original)) = name.strip_prefix("tt-").and_then(|s| s.split_once('-')) else {
        return name;
    };
    if id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()) && !original.is_empty()
        && path.is_some_and(|path| paths::is_uploaded(path) && paths::file_name(path) == name)
    {
        original
    } else {
        name
    }
}

/// What was said, and the files it ends with: the paths of files sent
/// from a phone, a line each, as the agent was told them.
fn uploads_named(text: &str) -> (String, Vec<AttachmentView>) {
    let mut lines: Vec<&str> = text.trim_end().lines().collect();
    let mut files = Vec::new();
    while let Some(last) = lines.last() {
        let path = last.trim().trim_matches(|c| c == '\'' || c == '"');
        if !paths::is_uploaded(path) {
            break;
        }
        let name = attachment_label(paths::file_name(path), Some(path)).to_string();
        let lower = name.to_ascii_lowercase();
        let image = [".png", ".jpg", ".jpeg", ".gif", ".webp", ".heic"].iter().any(|ext| lower.ends_with(ext));
        files.push(AttachmentView {
            name,
            image,
            picture: None,
            path: Some(path.to_string()),
        });
        lines.pop();
    }
    files.reverse();
    if files.is_empty() {
        return (text.to_string(), files);
    }
    (lines.join("\n").trim_end().to_string(), files)
}

/// Whether an item is something the agent did (thought, looked, ran,
/// changed, used), not something said.
fn is_work(item: &Item) -> bool {
    match item {
        // What a sub-agent came back with stands on its own.
        Item::Tool { name, .. } => name != "agent_report",
        Item::Thinking { .. } | Item::Command { .. } | Item::Edit { .. } => true,
        _ => false,
    }
}

/// What a run of work came to, for its one line: each kind counted, in the
/// order the agent first did it.
#[derive(Default)]
struct Tally {
    /// Kinds as first done: `look`, `search`, `run`, `edit`, `tool`.
    order: Vec<&'static str>,
    files_read: Vec<String>,
    searches: usize,
    ran: usize,
    files_edited: Vec<String>,
    tools: usize,
    failed: usize,
}

impl Tally {
    fn of(items: &[Item]) -> Self {
        let mut tally = Self::default();
        for item in items {
            match item {
                Item::Command { looks, status, .. } if looks.is_empty() => {
                    tally.saw("run");
                    tally.ran += 1;
                    tally.failed += usize::from(*status == Status::Failed);
                }
                Item::Command { looks, .. } => {
                    for look in looks {
                        match look.kind {
                            LookKind::Search => {
                                tally.saw("search");
                                tally.searches += 1;
                            }
                            LookKind::Read | LookKind::List => {
                                tally.saw("look");
                                if !tally.files_read.contains(&look.target) {
                                    tally.files_read.push(look.target.clone());
                                }
                            }
                        }
                    }
                }
                Item::Edit { files, status, .. } => {
                    tally.saw("edit");
                    for file in files {
                        if !tally.files_edited.contains(&file.path) {
                            tally.files_edited.push(file.path.clone());
                        }
                    }
                    tally.failed += usize::from(*status == Status::Failed);
                }
                Item::Tool { status, .. } => {
                    tally.saw("tool");
                    tally.tools += 1;
                    tally.failed += usize::from(*status == Status::Failed);
                }
                _ => {}
            }
        }
        tally
    }

    fn saw(&mut self, kind: &'static str) {
        if !self.order.contains(&kind) {
            self.order.push(kind);
        }
    }

    /// The one kind it was all of, as a fold's icon; else a group's.
    fn icon(&self) -> &'static str {
        match self.order.as_slice() {
            ["search"] | ["look", "search"] | ["search", "look"] => "look",
            [one] => one,
            _ => "group",
        }
    }

    /// "Ran 3 commands, edited a file".
    fn label(&self) -> String {
        let parts: Vec<String> = self
            .order
            .iter()
            .map(|kind| {
                let (key, count) = match *kind {
                    "look" => ("chat-group-read", self.files_read.len()),
                    "search" => ("chat-group-searched", self.searches),
                    "run" => ("chat-group-ran", self.ran),
                    "edit" => ("chat-group-edited", self.files_edited.len()),
                    _ => ("chat-group-used", self.tools),
                };
                let mut args = FluentArgs::new();
                args.set("count", count as i64);
                tr_args(key, &args)
            })
            .collect();
        let label = parts.join(&tr("chat-list-sep"));
        let mut chars = label.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().chain(chars).collect(),
            None => label,
        }
    }
}

/// What a fold shows besides its line: a word on how it went, and what
/// opening it shows -- made while it is open.
struct Shown {
    badge: Option<String>,
    can_open: bool,
    body: Option<FoldBody>,
}

fn state_word(status: Status, resting: bool) -> &'static str {
    match status {
        // Nothing runs while the agent rests: what still says it does was
        // cut off (an interrupted turn).
        Status::Running if resting => "stopped",
        Status::Running => "running",
        Status::Done => "done",
        Status::Failed => "failed",
        Status::Declined => "declined",
    }
}

fn ask_view(ask: &Ask) -> AskView {
    let place = ask.cwd.as_ref().map(|dir| {
        let mut args = FluentArgs::new();
        // The phone cannot infer the host's home from a Users or home
        // directory. An approval must keep the drive and the account.
        args.set("dir", dir.as_str());
        tr_args("chat-ask-in", &args)
    });
    let asking = ask.kind == AskKind::Question;
    AskView {
        id: ask.id.clone(),
        label: tr(if asking { "agent-kind-question" } else { "agent-kind-permission" }),
        question: match ask.kind {
            AskKind::Command => tr("chat-ask-command"),
            AskKind::Edit => tr("chat-ask-edit"),
            AskKind::Tool if ask.network_access => tr("chat-ask-access"),
            AskKind::Tool => tr("chat-ask-tool"),
            AskKind::Access => tr("chat-ask-access"),
            // One question is the card's own; several are listed under it.
            AskKind::Question if ask.id.starts_with(crate::CODEX_PICK) => tr("chat-pick-codex-thread"),
            AskKind::Question => match &ask.questions[..] {
                [only] => only.question.clone(),
                _ => tr("chat-ask-questions"),
            },
        },
        body: ask.body.clone(),
        reason: ask.reason.clone().filter(|r| !r.trim().is_empty()),
        place,
        choices: ask
            .choices
            .iter()
            .map(|choice| match choice {
                Choice::Accept => ChoiceView {
                    id: "accept",
                    label: tr(if asking { "chat-choice-answer" } else { "chat-choice-accept" }),
                    lead: true,
                },
                Choice::AcceptForSession => ChoiceView {
                    id: "accept_for_session",
                    label: tr("chat-choice-session"),
                    lead: false,
                },
                Choice::Decline => ChoiceView {
                    id: "decline",
                    label: tr(if ask.cancel_turn { "chat-choice-cancel-turn" } else { "chat-choice-decline" }),
                    lead: false,
                },
            })
            .collect(),
        terminal: ask.choices.is_empty().then(|| tr("chat-ask-terminal")),
        questions: ask
            .questions
            .iter()
            .map(|q| QuestionView {
                question: q.question.clone(),
                header: q.header.clone(),
                multi: q.multi,
                options: q
                    .options
                    .iter()
                    .map(|o| QuestionOptionView {
                        label: o.label.clone(),
                        description: o.description.clone(),
                    })
                    .collect(),
            })
            .collect(),
    }
}

fn problem_view(need: Option<Need>, detail: &str, agent_id: &str, can_load: bool) -> ProblemView {
    let retry = || {
        Some(ActionView {
            id: "retry",
            label: tr("chat-retry"),
        })
    };
    let terminal = || {
        Some(ActionView {
            id: "terminal",
            label: tr("chat-open-terminal"),
        })
    };
    let (key, action) = match need {
        Some(Need::PiExtension) => (
            "chat-need-pi-extension",
            Some(ActionView {
                id: "install",
                label: tr("chat-install"),
            }),
        ),
        // The bridge can have the agent take the extension in: one tap.
        Some(Need::PiRestart) if can_load => (
            "chat-need-pi-load",
            Some(ActionView {
                id: "load",
                label: {
                    let mut args = FluentArgs::new();
                    args.set("agent", display_name(agent_id));
                    tr_args("chat-load", &args)
                },
            }),
        ),
        Some(Need::PiRestart) => ("chat-need-pi-restart", retry()),
        Some(Need::CodexDaemon) => ("chat-need-codex-daemon", retry()),
        Some(Need::CodexThread) if detail == crate::CODEX_UNCERTAIN => ("chat-uncertain-codex-thread", retry()),
        Some(Need::CodexThread) => ("chat-need-codex-thread", retry()),
        Some(Need::OpenCodeService) => ("chat-need-opencode-service", retry()),
        Some(Need::OpenCodeSession) => ("chat-need-opencode-session", retry()),
        Some(Need::OpenCodeUpgrade) => ("chat-need-opencode-upgrade", retry()),
        // Nothing to do here: the terminal is where the agent is.
        Some(Need::NotHere) => ("chat-need-not-here", terminal()),
        Some(Need::Unsupported) => ("chat-need-unsupported", terminal()),
        Some(Need::Bridge) => ("chat-need-bridge", terminal()),
        None => ("chat-ended", retry()),
    };
    ProblemView {
        text: {
            let mut args = FluentArgs::new();
            args.set("agent", display_name(agent_id));
            args.set("command", crate::reload_command(agent_id));
            tr_args(key, &args)
        },
        detail: detail.to_string(),
        action,
    }
}

/// A row's id.
fn row_id(row: &Row) -> &str {
    match row {
        Row::User { id, .. } | Row::Text { id, .. } | Row::Fold { id, .. } | Row::Note { id, .. } | Row::Group { id, .. } => id,
    }
}

/// Now, in unix seconds.
fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// What a command is: as its bridge says, else as its name tells.
fn command_kind(command: &CommandInfo) -> CommandKind {
    match command.kind {
        Some(kind) => kind,
        None if command.name.starts_with('$') || command.name.starts_with("/skill:") => CommandKind::Skill,
        None => CommandKind::Command,
    }
}

/// The command `text` begins with, when it begins with one: `/name`, a
/// word of its own (not a path such as `/usr/bin`).
fn command_typed<'a>(agent: &str, text: &'a str) -> Option<&'a str> {
    if agent == "claude" {
        return crate::claude_command(text);
    }
    let word = text.split_whitespace().next()?;
    let name = word.strip_prefix('/')?;
    let mut chars = name.chars();
    let first = chars.next()?;
    (first.is_ascii_alphabetic() && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))).then_some(word)
}

pub fn display_name(agent: &str) -> String {
    match agent {
        "codex" => "Codex".into(),
        "pi" => "Pi".into(),
        "omp" => "OMP".into(),
        "claude" => "Claude".into(),
        "opencode" => "OpenCode".into(),
        other => {
            let mut chars = other.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect())
                .unwrap_or_default()
        }
    }
}

/// The words a busy chat is said by in turn (`chat-busy-words`, split at
/// `|`), in the person's language.
fn busy_words() -> Vec<String> {
    tr("chat-busy-words")
        .split('|')
        .map(str::trim)
        .filter(|word| !word.is_empty())
        .map(str::to_string)
        .collect()
}

/// A note's first line as the label of its fold: without the marks of a
/// heading or of bold, at its start or after whom it is from ("Dreamer:
/// ## Today" is "Dreamer: Today").
fn note_label(line: &str) -> String {
    let unmarked = |said: &str| {
        said.trim()
            .trim_start_matches('#')
            .trim()
            .trim_matches('*')
            .trim()
            .to_string()
    };
    let line = line.trim();
    match line.split_once(": ") {
        Some((from, said)) if !from.is_empty() && !from.contains(char::is_whitespace) => {
            format!("{from}: {}", unmarked(said))
        }
        _ => unmarked(line),
    }
}

/// The first line of a command, cut short.
fn short_command(command: &str) -> String {
    let line = command.lines().next().unwrap_or_default().trim();
    let mut out: String = line.chars().take(COMMAND_CHARS).collect();
    if line.chars().count() > COMMAND_CHARS || command.lines().nth(1).is_some() {
        out.push('…');
    }
    out
}

fn file_name(path: &str) -> String {
    paths::file_name(path).to_string()
}

/// A file the bridge showed, laid out: code in lines of coloured runs,
/// Markdown in blocks, a picture as it is, or the words for why not.
fn file_view(file: FileShown) -> FileView {
    let mut view = FileView {
        name: file_name(&file.path),
        size: size_words(file.size),
        path: file.path,
        kind: "none",
        lines: Vec::new(),
        blocks: Vec::new(),
        picture: None,
        note: None,
    };
    if let Some(error) = file.error {
        view.note = Some(tr(match error.as_str() {
            "missing" => "chat-file-missing",
            "folder" => "chat-file-folder",
            "binary" => "chat-file-binary",
            "too_big" => "chat-file-too-big",
            _ => "chat-file-unreadable",
        }));
        return view;
    }
    if let Some(picture) = file.picture {
        view.kind = "picture";
        view.picture = Some(picture);
        return view;
    }
    let text = file.text.unwrap_or_default();
    if file.cut {
        let mut args = FluentArgs::new();
        args.set("size", size_words(text.len() as u64));
        view.note = Some(tr_args("chat-file-cut", &args));
    }
    if file.language.as_deref() == Some("markdown") {
        view.kind = "markdown";
        view.blocks = blocks(&text);
    } else {
        view.kind = "code";
        view.lines = code_lines(&text, &file.spans);
    }
    view
}

/// `text` in lines, each in runs of one colour, as `spans` (byte ranges,
/// in order) colour it: an overlap or a range off a character's edge is
/// let go.
fn code_lines(text: &str, spans: &[(u32, u32, String)]) -> Vec<Vec<CodeRun>> {
    let mut runs: Vec<(usize, usize, Option<&str>)> = Vec::new();
    let mut at = 0;
    for (start, end, kind) in spans {
        let (start, end) = ((*start as usize).max(at), (*end as usize).min(text.len()));
        if end <= start || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            continue;
        }
        if start > at {
            runs.push((at, start, None));
        }
        runs.push((start, end, Some(kind.as_str())));
        at = end;
    }
    if at < text.len() {
        runs.push((at, text.len(), None));
    }
    let mut lines = vec![Vec::new()];
    for (start, end, kind) in runs {
        for (n, piece) in text[start..end].split('\n').enumerate() {
            if n > 0 {
                lines.push(Vec::new());
            }
            if !piece.is_empty() {
                lines.last_mut().expect("a line").push(CodeRun {
                    t: piece.trim_end_matches('\r').to_string(),
                    k: kind.map(str::to_string),
                });
            }
        }
    }
    // A file that ends its last line has no line after it.
    if text.ends_with('\n') && lines.len() > 1 && lines.last().is_some_and(Vec::is_empty) {
        lines.pop();
    }
    lines
}

/// A file's size as a person reads it: "830 B", "12 KB", "1.4 MB".
fn size_words(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} B")
    } else if b < KB * KB {
        format!("{:.0} KB", (b / KB).max(1.0))
    } else if b < KB * KB * KB {
        format!("{:.1} MB", b / KB / KB)
    } else {
        format!("{:.1} GB", b / KB / KB / KB)
    }
}

fn last_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

/// The changes of the files, `DIFF_LINES` of them at most. One that is not
/// shown whole, for that or as the bridge told less of it, ends with `…`:
/// who lets it be made reads it here.
fn diff_files(files: &[FileEdit]) -> Vec<DiffFile> {
    let mut left = DIFF_LINES;
    files
        .iter()
        .map(|file| {
            let mut lines: Vec<DiffLine> = Vec::new();
            // The lines it adds and removes that are still to be shown.
            let mut unshown = u64::from(file.added) + u64::from(file.removed);
            let mut whole = true;
            for (kind, line) in diff::lines(&file.diff) {
                let (t, s) = match kind {
                    diff::Line::Header => continue,
                    // A bare `@@` (a diff made up from what was asked) says
                    // nothing of where.
                    diff::Line::Hunk if line.trim() == "@@" => continue,
                    diff::Line::Hunk => ("hunk", line),
                    diff::Line::Added => ("add", &line[1..]),
                    diff::Line::Removed => ("del", &line[1..]),
                    diff::Line::Context => ("ctx", line.strip_prefix(' ').unwrap_or(line)),
                };
                if left == 0 {
                    whole = false;
                    break;
                }
                if matches!(kind, diff::Line::Added | diff::Line::Removed) {
                    unshown = unshown.saturating_sub(1);
                }
                lines.push(DiffLine { t, s: s.to_string() });
                left -= 1;
            }
            // Once: a bridge that told less of it has said so.
            let said = lines
                .last()
                .is_some_and(|last| (last.t, last.s.as_str()) == ("ctx", "…"));
            if (!whole || unshown > 0) && !said {
                lines.push(DiffLine {
                    t: "ctx",
                    s: "…".into(),
                });
            }
            DiffFile {
                path: file.path.clone(),
                lines,
            }
        })
        .collect()
}

/// The shortest turn whose time is said ("Worked for 2 s").
const WORKED_SAID: u64 = 2;

/// A usage limit, as said: "5-hour" -- "23% used · resets in 2h 13m".
fn limit_view(limit: &crate::UsageLimit) -> LimitView {
    let label = match limit.kind.as_str() {
        "five_hour" => tr("chat-context-limit-five-hour"),
        "seven_day" => tr("chat-context-limit-seven-day"),
        "daily" => tr("chat-context-limit-daily"),
        "monthly" => tr("chat-context-limit-monthly"),
        // A window of a length that has no name.
        "usage" => tr("chat-context-limit-usage"),
        // Another the agent names (a gateway's `spend_limit`): its name.
        other => {
            let words = other.replace('_', " ");
            let mut chars = words.chars();
            chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
        }
    };
    let mut args = FluentArgs::new();
    args.set("percent", percent_of((limit.percent / 100.0) as f32));
    let now = now();
    let value = match limit.resets_at.filter(|&at| at > now) {
        Some(at) => {
            args.set("time", duration_words(at - now));
            tr_args("chat-context-limit-used", &args)
        }
        None => tr_args("chat-context-limit-used-alone", &args),
    };
    // A plan runs out sooner than it seems: amber from 70%, red from 90%.
    let fill = if limit.percent.is_finite() { (limit.percent / 100.0).clamp(0.0, 1.0) as f32 } else { 0.0 };
    let level = match fill {
        f if f >= 0.9 => "full",
        f if f >= 0.7 => "high",
        _ => "ok",
    };
    LimitView { label, value, fill, level }
}

/// A time, as said: "12 s", "1 min 5 s", "2 h 3 min", "3 d 4 h".
fn duration_words(seconds: u64) -> String {
    let mut args = FluentArgs::new();
    match seconds {
        0..=59 => {
            args.set("s", seconds as i64);
            tr_args("chat-time-s", &args)
        }
        60..=3599 => {
            args.set("m", (seconds / 60) as i64);
            args.set("s", (seconds % 60) as i64);
            tr_args("chat-time-ms", &args)
        }
        3600..=86_399 => {
            args.set("h", (seconds / 3600) as i64);
            args.set("m", (seconds % 3600 / 60) as i64);
            tr_args("chat-time-hm", &args)
        }
        _ => {
            args.set("d", (seconds / 86_400) as i64);
            args.set("h", (seconds % 86_400 / 3600) as i64);
            tr_args("chat-time-dh", &args)
        }
    }
}

/// Tokens, short: 950, 1.2k, 74k, 1.3M.
fn token_count(n: u64) -> String {
    let short = |value: f64, unit: &str| {
        let shown = if value < 10.0 { format!("{value:.1}") } else { format!("{value:.0}") };
        format!("{}{unit}", shown.trim_end_matches(".0"))
    };
    match n {
        0..=999 => n.to_string(),
        1_000..=999_499 => short(n as f64 / 1_000.0, "k"),
        _ => short(n as f64 / 1_000_000.0, "M"),
    }
}

/// A share as said: "37%"; "<1%" for a little.
fn percent_of(share: f32) -> String {
    let percent = (share * 100.0).round();
    if percent < 1.0 && share > 0.0 {
        "<1%".to_string()
    } else {
        format!("{percent:.0}%")
    }
}

fn dollars(cost: f64) -> String {
    if cost < 0.01 {
        format!("${cost:.3}")
    } else {
        format!("${cost:.2}")
    }
}

fn part_kind(kind: PartKind) -> &'static str {
    match kind {
        PartKind::System => "system",
        PartKind::Tools => "tools",
        PartKind::Instructions => "instructions",
        PartKind::User => "user",
        PartKind::Assistant => "assistant",
        PartKind::Thinking => "thinking",
        PartKind::ToolUse => "tool_use",
        PartKind::Summary => "summary",
        PartKind::Messages => "messages",
        PartKind::Other => "other",
    }
}

fn part_label(kind: PartKind) -> &'static str {
    match kind {
        PartKind::System => "chat-context-system",
        PartKind::Tools => "chat-context-tools",
        PartKind::Instructions => "chat-context-instructions",
        PartKind::User => "chat-context-user",
        PartKind::Assistant => "chat-context-assistant",
        PartKind::Thinking => "chat-context-thinking",
        PartKind::ToolUse => "chat-context-tool-use",
        PartKind::Summary => "chat-context-summary",
        PartKind::Messages => "chat-context-messages",
        PartKind::Other => "chat-context-other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(id: &str, command: &str, status: Status, looks: Vec<Look>) -> Item {
        Item::Command {
            id: id.into(),
            command: command.into(),
            status,
            output: String::new(),
            exit: None,
            looks,
            pictures: Vec::new(),
        }
    }

    fn read(target: &str) -> Look {
        Look {
            kind: LookKind::Read,
            target: target.into(),
            path: None,
        }
    }

    #[test]
    fn switching_a_native_binding_drops_held_messages_and_the_old_transcript() {
        let mut chat = Chat::new(2, "soul");
        chat.apply(Ev::Binding { id: "a".into(), session_key: Some("session-a".into()) });
        chat.apply(Ev::History { items: vec![Item::Text {id:"one".into(),text:"first".into()}], more: false, reset: true });
        let id = chat.sending("for the first conversation", &[]).unwrap();
        chat.hold(&id);
        chat.apply(Ev::Binding { id: "b".into(), session_key: Some("session-b".into()) });
        assert!(chat.view().rows.is_empty());
        assert!(chat.take_held().is_empty());
        assert_eq!(chat.view().binding.as_deref(),Some("b"));
    }

    #[test]
    fn a_named_conversation_keeps_what_was_typed_before_it_and_drops_another_ones() {
        let mut chat = Chat::new(2, "codex");
        let shown = |chat: &Chat| serde_json::to_string(&chat.view().rows).unwrap();
        // Typed while the channel opened: kept when the conversation is named.
        let early = chat.sending("typed while it opened", &[]).unwrap();
        chat.hold(&early);
        chat.apply(Ev::Conversation { id: "codex:a".into() });
        assert_eq!(chat.view().binding.as_deref(), Some("codex:a"));
        assert_eq!(chat.view().session_key.as_deref(), Some("codex:a"));
        assert!(shown(&chat).contains("typed while it opened"));
        // Another conversation, or none: nothing of the one before stays.
        for next in ["codex:b", ""] {
            chat.apply(Ev::History { items: vec![Item::Text { id: "one".into(), text: "first".into() }], more: false, reset: true });
            let id = chat.sending("for the one before", &[]).unwrap();
            chat.hold(&id);
            assert!(shown(&chat).contains("for the one before"));
            chat.apply(Ev::Conversation { id: next.into() });
            assert!(chat.view().rows.is_empty());
            assert_eq!(chat.view().binding.as_deref(), Some(next));
            assert_eq!(chat.view().session_key.as_deref(), (!next.is_empty()).then_some(next));
        }
    }

    #[test]
    fn a_codex_pick_keeps_an_unsent_draft_even_if_history_has_the_same_text() {
        let mut chat = Chat::new(1, "codex");
        let id = format!("{}1", crate::CODEX_PICK);
        let early = chat.sending("continue", &[]).unwrap();
        chat.apply(Ev::Ask { ask: Ask {
            id: id.clone(), kind: AskKind::Question, network_access: false, cancel_turn: false,
            body: String::new(), reason: None, cwd: None, choices: vec![Choice::Accept], questions: vec![],
        }});
        assert!(chat.resend(&early).is_none());
        chat.apply(Ev::Conversation { id: "codex:a".into() });
        chat.apply(Ev::Resolved { id });
        chat.apply(Ev::Hello { protocol: crate::PROTOCOL, agent: "codex".into(), title: None, guessed: false });
        let message = |id: &str| Item::User { id: id.into(), text: "continue".into(), attachments: vec![] };
        chat.apply(Ev::History { items: vec![message("old")], more: false, reset: true });
        assert!(chat.take_held().is_empty());
        assert_eq!(chat.view().rows.len(), 2);
        assert_eq!(chat.resend(&early), Some(("continue".into(), vec![])));
        chat.apply(Ev::Item { item: message("new"), partial: false });
        assert!(chat.outgoing.is_empty());
    }

    #[test]
    fn looks_fold_together_and_running_work_stops_with_the_agent() {
        let mut chat = Chat::new(1, "codex");
        chat.apply(Ev::Hello {
            protocol: 1,
            agent: "codex".into(),
            title: Some("Fix it".into()),
            guessed: false,
        });
        chat.apply(Ev::History {
            items: vec![
                Item::User {
                    id: "u".into(),
                    text: "fix".into(),
                    attachments: vec![],
                },
                command("c1", "sed -n 1,9p a.rs", Status::Done, vec![read("a.rs")]),
                command("c2", "cat b.rs", Status::Done, vec![read("b.rs"), read("a.rs")]),
                command("c3", "cargo test", Status::Running, vec![]),
            ],
            more: true,
            reset: true,
        });
        chat.apply(Ev::State {
            state: AgentState::Working,
            since: Some(5),
        });
        // Two things done: one line, which opens on them.
        chat.toggle("group:c1");
        let view = chat.view();
        assert_eq!(view.agent, "Codex");
        assert_eq!(view.title, "Fix it");
        assert!(view.more && view.can_stop && view.can_send);
        assert_eq!(view.rows.len(), 2, "{:?}", view.rows);
        let Row::Group { state: "running", rows, .. } = &view.rows[1] else {
            panic!("not a running group: {:?}", view.rows[1]);
        };
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert!(matches!(&rows[0], Row::Fold { icon: "look", id, .. } if id == "c1"));
        assert!(matches!(&rows[1], Row::Fold { icon: "run", state: "running", .. }));
        assert!(view.busy.is_some());
        // Said by the words of its language in turn.
        assert!(view.busy_words.len() > 1, "{:?}", view.busy_words);

        chat.apply(Ev::State {
            state: AgentState::Idle,
            since: Some(9),
        });
        let view = chat.view();
        let Row::Group { state: "stopped", rows, .. } = &view.rows[1] else {
            panic!("not a stopped group: {:?}", view.rows[1]);
        };
        assert!(matches!(&rows[1], Row::Fold { state: "stopped", .. }));
        assert!(view.busy.is_none() && !view.can_stop);
        assert!(view.busy_words.is_empty());
    }

    #[test]
    fn a_prepend_identifies_the_former_work_row_among_closed_runs() {
        for looks in [false, true] {
            let work = |id| {
                command(
                    id,
                    "read",
                    Status::Done,
                    if looks { vec![read("file")] } else { vec![] },
                )
            };
            let reply = |id: &str| Item::Text {
                id: id.into(),
                text: "reply".into(),
            };
            let mut chat = Chat::new(1, "codex");
            chat.apply(Ev::History {
                items: vec![work("old-a"), work("old-b")],
                reset: true,
                more: true,
            });
            for item in [reply("concurrent"), work("later-a"), work("later-b")] {
                chat.apply(Ev::Item {
                    item,
                    partial: false,
                });
            }
            chat.apply(Ev::History {
                items: vec![
                    work("earliest-a"),
                    work("earliest-b"),
                    reply("earlier"),
                    work("joined"),
                ],
                reset: false,
                more: false,
            });
            let view = chat.view();
            let anchors: Vec<_> = view
                .rows
                .iter()
                .filter_map(|row| match row {
                    Row::Fold {
                        id,
                        earlier_item,
                        open,
                        ..
                    }
                    | Row::Group {
                        id,
                        earlier_item,
                        open,
                        ..
                    } => earlier_item
                        .as_ref()
                        .map(|item| (id.as_str(), item.as_str(), *open)),
                    _ => None,
                })
                .collect();
            assert_eq!(
                anchors,
                [(
                    if looks { "joined" } else { "group:joined" },
                    "old-a",
                    false
                )]
            );
        }
    }

    #[test]
    fn items_are_replaced_by_id_and_older_history_goes_first() {
        let mut chat = Chat::new(1, "pi");
        chat.apply(Ev::History {
            items: vec![command("c", "make", Status::Running, vec![])],
            more: true,
            reset: true,
        });
        chat.apply(Ev::item(command("c", "make", Status::Done, vec![])));
        chat.apply(Ev::History {
            items: vec![Item::User {
                id: "old".into(),
                text: "earlier".into(),
                attachments: vec![],
            }],
            more: false,
            reset: false,
        });
        let view = chat.view();
        assert_eq!(view.rows.len(), 2);
        assert!(matches!(&view.rows[0], Row::User { id, .. } if id == "old"));
        assert!(matches!(&view.rows[1], Row::Fold { state: "done", .. }));
        assert!(!view.more);
    }

    #[test]
    fn a_command_row_says_what_has_happened_yet() {
        let label = |status: Status, state: AgentState| {
            let mut chat = Chat::new(1, "codex");
            chat.apply(Ev::State { state, since: None });
            chat.apply(Ev::Item {
                item: Item::Command {
                    id: "c".into(),
                    command: "make".into(),
                    status,
                    output: String::new(),
                    exit: None,
                    looks: vec![],
                    pictures: Vec::new(),
                },
                partial: false,
            });
            match &chat.view().rows[0] {
                Row::Fold { label, .. } => label.clone(),
                other => panic!("not a fold: {other:?}"),
            }
        };
        assert_eq!(label(Status::Running, AgentState::Blocked), tr_args("chat-running", &{
            let mut args = FluentArgs::new();
            args.set("command", "make");
            args
        }));
        assert_ne!(label(Status::Done, AgentState::Idle), label(Status::Running, AgentState::Working));
        // Turned down: never ran.
        assert_eq!(label(Status::Declined, AgentState::Idle), "make");
    }

    #[test]
    fn network_tool_cards_use_the_access_prompt_only_when_marked() {
        let mut line = serde_json::json!({"ev": "ask", "ask": {
            "id": "7", "kind": "tool", "body": "network example.com (https)",
            "reason": "fetch crates", "choices": ["accept", "decline"]
        }});
        let show = |line: &serde_json::Value| {
            let mut chat = Chat::new(1, "codex");
            assert!(chat.line(&line.to_string()));
            chat.view().ask.unwrap()
        };
        assert_eq!(show(&line).question, tr("chat-ask-tool"));
        line["ask"]["network_access"] = true.into();
        let card = show(&line);
        assert_eq!(card.question, tr("chat-ask-access"));
        assert_eq!(card.body, "network example.com (https)");
        assert_eq!(card.reason.as_deref(), Some("fetch crates"));
        let choices: Vec<_> = card.choices.iter().map(|c| c.id).collect();
        assert_eq!(choices, ["accept", "decline"]);
        assert!(card.terminal.is_none());
        assert_eq!(card.choices[1].label, tr("chat-choice-decline"));
        line["ask"]["cancel_turn"] = true.into();
        assert_eq!(show(&line).choices[1].label, tr("chat-choice-cancel-turn"));
    }

    #[test]
    fn asks_show_until_resolved_and_problems_hide_them() {
        let mut chat = Chat::new(1, "codex");
        chat.apply(Ev::State {
            state: AgentState::Blocked,
            since: None,
        });
        chat.apply(Ev::Ask {
            ask: Ask {
                id: "7".into(),
                kind: AskKind::Command,
                network_access: false,
                cancel_turn: false,
                body: "rm -rf build".into(),
                reason: None,
                cwd: Some("/home/me/project".into()),
                choices: vec![Choice::Accept, Choice::AcceptForSession, Choice::Decline],
                questions: Vec::new(),
            },
        });
        let ask = chat.view().ask.unwrap();
        assert_eq!(ask.id, "7");
        assert_eq!(ask.choices.iter().filter(|c| c.lead).count(), 1);
        assert!(ask.place.unwrap().contains("/home/me/project"));
        assert!(ask.terminal.is_none(), "answered here");
        chat.apply(Ev::Resolved { id: "7".into() });
        assert!(chat.view().ask.is_none());

        // OMP asks in its terminal only: shown, with the way there.
        chat.apply(Ev::Ask {
            ask: Ask {
                id: "t1".into(),
                kind: AskKind::Tool,
                network_access: false,
                cancel_turn: false,
                body: "web_search {\"query\":\"x\"}".into(),
                reason: None,
                cwd: None,
                choices: vec![],
                questions: Vec::new(),
            },
        });
        let ask = chat.view().ask.unwrap();
        assert!(ask.choices.is_empty() && ask.terminal.is_some());
        chat.apply(Ev::Resolved { id: "t1".into() });
        assert!(chat.view().ask.is_none());

        // More than the sandbox lets it do: asked as permissions, not as a
        // tool.
        chat.apply(Ev::Ask {
            ask: Ask {
                id: "8".into(),
                kind: AskKind::Access,
                network_access: false,
                cancel_turn: false,
                body: "network\nwrite /w/out".into(),
                reason: Some("to fetch crates".into()),
                cwd: None,
                choices: vec![Choice::Accept, Choice::AcceptForSession, Choice::Decline],
                questions: Vec::new(),
            },
        });
        let ask = chat.view().ask.unwrap();
        assert_eq!(
            (ask.label, ask.question),
            (tr("agent-kind-permission"), tr("chat-ask-access"))
        );
        chat.apply(Ev::Resolved { id: "8".into() });

        chat.ended(true, "error: unrecognized subcommand 'chat'");
        let view = chat.view();
        assert_eq!(view.state, "problem");
        assert!(!view.can_send);
        // Nothing to do here but go to the terminal.
        assert_eq!(view.problem.unwrap().action.map(|a| a.id), Some("terminal"));
    }

    #[test]
    fn what_a_restarted_agent_asked_goes_with_its_history() {
        let mut chat = Chat::new(1, "omp");
        chat.apply(Ev::Ask {
            ask: Ask {
                id: "t1".into(),
                kind: AskKind::Command,
                network_access: false,
                cancel_turn: false,
                body: "make".into(),
                reason: None,
                cwd: None,
                choices: vec![],
                questions: Vec::new(),
            },
        });
        assert!(chat.view().ask.is_some());
        // The bridge found the agent again, started anew: all it says is
        // what it still asks.
        chat.apply(Ev::History {
            items: vec![],
            more: false,
            reset: true,
        });
        assert!(chat.view().ask.is_none());
    }

    #[test]
    fn the_title_is_as_last_said_and_a_guess_lasts_the_channel() {
        let hello = |title: Option<&str>, guessed: bool| Ev::Hello {
            protocol: crate::PROTOCOL,
            agent: "codex".into(),
            title: title.map(str::to_string),
            guessed,
        };
        let mut chat = Chat::new(1, "codex");
        chat.apply(hello(Some("Fix login"), true));
        assert_eq!(chat.view().title, "Fix login");
        assert!(chat.view().guessed.is_some());
        chat.apply(Ev::History {
            items: vec![Item::Text { id: "a".into(), text: "hi".into() }],
            more: false,
            reset: true,
        });
        // Older Codex bridges repeat the greeting on rename without replaying history.
        chat.apply(hello(Some("Login"), false));
        let view = chat.view();
        assert_eq!(view.title, "Login");
        assert!(view.guessed.is_some());
        assert_eq!(view.state, "idle");
        assert_eq!(view.busy, None);
        chat.apply(Ev::State { state: AgentState::Working, since: Some(7) });
        chat.apply(hello(None, false));
        let view = chat.view();
        assert_eq!(view.title, "");
        assert_eq!((view.state, view.since), ("working", Some(7)));
        chat.reconnecting();
        chat.apply(hello(None, false));
        assert!(chat.view().guessed.is_none());
        assert_eq!(chat.view().state_label, tr("chat-reconnecting"));
    }

    #[test]
    fn a_chat_that_let_go_of_its_start_asks_for_no_more_before_it() {
        let mut chat = Chat::new(1, "pi");
        let said = |n: usize| Item::Text {
            id: format!("a{n}"),
            text: "ok".into(),
        };
        chat.apply(Ev::History {
            items: vec![said(0)],
            more: true,
            reset: true,
        });
        assert!(chat.view().more);
        for n in 1..=ITEMS_KEPT {
            chat.apply(Ev::item(said(n)));
        }
        // What the bridge would send next is from before c0, which went.
        let view = chat.view();
        assert_eq!(view.rows.len(), ITEMS_KEPT);
        assert!(!view.more);
    }

    #[test]
    fn work_between_two_things_said_is_one_line_that_opens_on_it() {
        let mut chat = Chat::new(1, "codex");
        let thought = Item::Thinking {
            id: "t".into(),
            text: "look first".into(),
        };
        let failed = Item::Command {
            id: "c2".into(),
            command: "make".into(),
            status: Status::Failed,
            output: String::new(),
            exit: Some(2),
            looks: vec![],
            pictures: Vec::new(),
        };
        let edit = Item::Edit {
            id: "e".into(),
            status: Status::Done,
            files: vec![FileEdit {
                path: "src/a.rs".into(),
                added: 1,
                removed: 0,
                diff: "@@\n+x".into(),
            }],
        };
        let said = Item::Text {
            id: "a".into(),
            text: "Done.".into(),
        };
        chat.apply(Ev::History {
            items: vec![thought, command("c1", "make", Status::Done, vec![]), failed, edit, said],
            more: false,
            reset: true,
        });
        let view = chat.view();
        assert_eq!(view.rows.len(), 2, "{:?}", view.rows);
        match &view.rows[0] {
            Row::Group {
                id,
                icon,
                label,
                badge,
                open,
                rows,
                ..
            } => {
                assert_eq!(id, "group:t");
                assert_eq!(*icon, "group");
                let mut ran = FluentArgs::new();
                ran.set("count", 2i64);
                let mut edited = FluentArgs::new();
                edited.set("count", 1i64);
                let lower = format!(
                    "{}{}{}",
                    tr_args("chat-group-ran", &ran),
                    tr("chat-list-sep"),
                    tr_args("chat-group-edited", &edited)
                );
                assert_eq!(label.to_lowercase(), lower.to_lowercase());
                assert!(badge.is_some(), "one failed");
                assert!(!open && rows.is_empty());
            }
            other => panic!("not a group: {other:?}"),
        }
        chat.toggle("group:t");
        let open_rows = |chat: &Chat| match &chat.view().rows[0] {
            Row::Group { open, rows, .. } => (*open, rows.len()),
            other => panic!("not a group: {other:?}"),
        };
        assert_eq!(open_rows(&chat), (true, 4));
        // A fold opened in it keeps it open; closing the group closes both.
        chat.toggle("group:t");
        chat.toggle("c1");
        assert_eq!(open_rows(&chat), (true, 4));
        chat.toggle("group:t");
        assert_eq!(open_rows(&chat), (false, 0));
        // Open for a fold's sake, it stays open as that fold closes.
        chat.toggle("c2");
        assert_eq!(open_rows(&chat), (true, 4));
        chat.toggle("c2");
        assert_eq!(open_rows(&chat), (true, 4));

        // One thing done, with its thought: one line still -- the thing's
        // own -- so the chat does not grow by a line and shrink by two as
        // the agent goes on.
        let mut chat = Chat::new(1, "codex");
        chat.apply(Ev::History {
            items: vec![
                Item::Thinking {
                    id: "t".into(),
                    text: "x".into(),
                },
                command("c1", "make", Status::Done, vec![]),
            ],
            more: false,
            reset: true,
        });
        let rows = chat.view().rows;
        assert_eq!(rows.len(), 1);
        let Row::Group { label, icon, .. } = &rows[0] else { panic!("{rows:?}") };
        assert_eq!(*icon, "run");
        assert!(label.contains("make"), "{label}");
        // That one thing declined is said to be, as its own fold says.
        let mut chat = Chat::new(1, "codex");
        chat.apply(Ev::History {
            items: vec![
                Item::Thinking {
                    id: "t".into(),
                    text: "x".into(),
                },
                command("c1", "rm -rf build", Status::Declined, vec![]),
            ],
            more: false,
            reset: true,
        });
        let rows = chat.view().rows;
        let Row::Group { state, badge, .. } = &rows[0] else { panic!("{rows:?}") };
        assert_eq!(*state, "declined");
        assert!(badge.is_some());
        // Its thought opened and closed again: the group stays as it was.
        chat.toggle("group:t");
        chat.toggle("t");
        chat.toggle("t");
        assert!(matches!(&chat.view().rows[0], Row::Group { open: true, .. }));

        // Thinking alone is its own fold.
        let mut chat = Chat::new(1, "codex");
        chat.apply(Ev::Item {
            item: Item::Thinking {
                id: "t".into(),
                text: "x".into(),
            },
            partial: false,
        });
        assert!(matches!(chat.view().rows[..], [Row::Fold { .. }]));
    }

    #[test]
    fn a_turn_says_how_long_it_worked_when_that_was_a_while() {
        let said = |id: &str| Item::Text {
            id: id.into(),
            text: "done".into(),
        };
        let mut chat = Chat::new(1, "pi");
        chat.apply(Ev::History {
            items: vec![said("a"), said("b"), said("c"), said("d")],
            more: false,
            reset: true,
        });
        for (after, seconds) in [("a", 1), ("b", 12), ("c", 65), ("d", 3725), ("gone", 30)] {
            chat.apply(Ev::Worked {
                id: format!("w-{after}"),
                after: after.into(),
                seconds,
                speed: None,
            });
        }
        // Said again, it stays one.
        chat.apply(Ev::Worked {
            id: "w-b".into(),
            after: "b".into(),
            seconds: 12,
            speed: None,
        });
        let rows = chat.view().rows;
        // Each note right after what it follows.
        assert!(matches!(&rows[2], Row::Note { .. }) && matches!(&rows[1], Row::Text { .. }), "{rows:?}");
        let said: Vec<String> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Note { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(said.len(), 3, "a turn of a second is not worth a line, nor one after what is not held: {said:?}");
        assert!(said[0].contains("12"), "{said:?}");
        assert!(said[1].contains('1') && said[1].contains('5'), "{said:?}");
        assert!(said[2].contains('1') && said[2].contains('2'), "{said:?}");
    }

    #[test]
    fn a_turn_says_how_fast_its_model_wrote_where_told_and_again_once_told() {
        let mut chat = Chat::new(1, "soul");
        chat.apply(Ev::History {
            items: vec![Item::Text {
                id: "a".into(),
                text: "done".into(),
            }],
            more: false,
            reset: true,
        });
        let note = |chat: &Chat| {
            chat.view()
                .rows
                .iter()
                .filter_map(|row| match row {
                    Row::Note { text, .. } => Some(text.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        chat.apply(Ev::Worked {
            id: "w".into(),
            after: "a".into(),
            seconds: 12,
            speed: None,
        });
        let before = note(&chat);
        assert_eq!(before.len(), 1);
        assert!(!before[0].contains("58"), "{before:?}");
        // The speed comes after the end was said: the same line, with it.
        chat.apply(Ev::Worked {
            id: "w".into(),
            after: "a".into(),
            seconds: 12,
            speed: Some(58),
        });
        let after = note(&chat);
        assert_eq!(after.len(), 1, "{after:?}");
        assert!(after[0].contains("12") && after[0].contains("58"), "{after:?}");
        // The context's details say it too, with how much the cache gave.
        chat.apply(Ev::Context {
            context: ContextInfo {
                used: Some(1_000),
                window: Some(100_000),
                parts: Vec::new(),
                compacts_at: None,
                totals: crate::Usage {
                    input: Some(100),
                    cache_read: Some(300),
                    cache_in_input: Some(false),
                    ..Default::default()
                },
                limits: Vec::new(),
            },
        });
        let totals: Vec<String> = chat.view().context.unwrap().totals.iter().map(|s| s.value.clone()).collect();
        assert!(totals.iter().any(|value| value == "75%"), "{totals:?}");
        assert!(totals.iter().any(|value| value.contains("58")), "{totals:?}");
        // A later turn that did not say: not the older turn's speed.
        chat.apply(Ev::Item {
            item: Item::Text {
                id: "b".into(),
                text: "again".into(),
            },
            partial: false,
        });
        chat.apply(Ev::Worked {
            id: "w2".into(),
            after: "b".into(),
            seconds: 20,
            speed: None,
        });
        let totals: Vec<String> = chat.view().context.unwrap().totals.iter().map(|s| s.value.clone()).collect();
        assert!(!totals.iter().any(|value| value.contains("58")), "{totals:?}");
    }

    #[test]
    fn the_cache_share_is_said_only_where_the_bridge_says_how_it_counts() {
        let usage = |input: u64, read: u64, written: u64, counted: Option<bool>| crate::Usage {
            input: Some(input),
            cache_read: Some(read).filter(|&n| n > 0),
            cache_write: Some(written).filter(|&n| n > 0),
            cache_in_input: counted,
            ..Default::default()
        };
        // Input read afresh only (Soul, Pi): the cache on top of it.
        assert_eq!(usage(100, 300, 100, Some(false)).cache_share(), Some(0.6));
        // Input counting the cached ones (Codex).
        assert_eq!(usage(9000, 4500, 0, Some(true)).cache_share(), Some(0.5));
        // Written but not read yet: none taken from it so far.
        assert_eq!(usage(100, 0, 400, Some(false)).cache_share(), Some(0.0));
        // A provider with no cache, and a bridge that does not say.
        assert_eq!(usage(100, 0, 0, Some(false)).cache_share(), None);
        assert_eq!(usage(100, 300, 0, None).cache_share(), None);
    }

    #[test]
    fn a_worked_note_is_said_aside_with_when_it_was_done() {
        let asked = |id: &str| Item::User {
            id: id.into(),
            text: "go".into(),
            attachments: Vec::new(),
        };
        let said = |id: &str| Item::Text {
            id: id.into(),
            text: "done".into(),
        };
        let mut chat = Chat::new(1, "codex");
        chat.apply(Ev::History {
            items: vec![asked("u1"), said("a"), asked("u2"), said("b"), asked("u3")],
            more: false,
            reset: true,
        });
        chat.apply(Ev::Times {
            times: vec![
                ("u1".into(), 1000),
                ("a".into(), 1150),
                ("u2".into(), 2000),
                ("b".into(), 2010),
                ("u3".into(), 2100),
            ],
        });
        // From when it was asked; and, where that would put it past what
        // came next (words sent while it worked), when its reply came.
        chat.apply(Ev::Worked {
            id: "w1".into(),
            after: "a".into(),
            seconds: 169,
            speed: None,
        });
        chat.apply(Ev::Worked {
            id: "w2".into(),
            after: "b".into(),
            seconds: 500,
            speed: None,
        });
        let notes: Vec<(bool, Option<u64>)> = chat
            .view()
            .rows
            .iter()
            .filter_map(|row| match row {
                Row::Note { aside, done, .. } => Some((*aside, *done)),
                _ => None,
            })
            .collect();
        assert_eq!(notes, vec![(true, Some(1169)), (true, Some(2010))]);
    }

    #[test]
    fn a_load_the_bridge_makes_by_itself_says_what_it_waits_for_not_a_problem() {
        let mut chat = Chat::new(1, "claude");
        // An older bridge's card first, then the new one loading by itself.
        chat.line(r#"{"ev":"error","need":"pi_restart","message":"not running","can_load":true}"#);
        assert!(chat.view().problem.is_some());
        chat.line(r#"{"ev":"loading","wait":"turn"}"#);
        let view = chat.view();
        assert!(view.problem.is_none(), "waiting is no problem");
        assert_eq!(view.state, "connecting");
        let mut args = FluentArgs::new();
        args.set("agent", "Claude");
        assert_eq!(view.state_label, tr_args("chat-loading-after-turn", &args));
        chat.line(r#"{"ev":"loading","wait":"field"}"#);
        assert_eq!(chat.view().state_label, tr_args("chat-loading-after-field", &args));
        chat.line(r#"{"ev":"loading","wait":"typed"}"#);
        assert_eq!(chat.view().state_label, tr_args("chat-loading", &args));
        // A reason from a newer bridge is said as loading.
        chat.line(r#"{"ev":"loading","wait":"elsewhere"}"#);
        assert_eq!(chat.view().state_label, tr_args("chat-loading", &args));
        // Loaded: the chat as ever, once what was said before came.
        chat.apply(Ev::Hello {
            protocol: 2,
            agent: "claude".into(),
            title: None,
            guessed: false,
        });
        assert_eq!(chat.view().state, "connecting", "its history is still to come");
        chat.apply(Ev::History {
            items: Vec::new(),
            more: false,
            reset: true,
        });
        assert_eq!(chat.view().state, "idle");
        // Given up: the card again, for the person.
        let mut chat = Chat::new(1, "claude");
        chat.line(r#"{"ev":"loading","wait":"typed"}"#);
        chat.line(r#"{"ev":"error","need":"pi_restart","message":"not running","can_load":true}"#);
        assert_eq!(chat.view().state, "problem");
    }

    #[test]
    fn a_tail_replacement_that_trims_history_requires_a_snapshot() {
        let mut chat = Chat::new(1, "codex");
        chat.apply(Ev::History {
            items: vec![Item::User { id: "u".into(), text: "question".into(), attachments: vec![] }],
            more: true,
            reset: true,
        });
        chat.limit = 2;
        chat.apply(Ev::State { state: AgentState::Working, since: None });
        let chunk = |text: &str| serde_json::to_string(&Ev::partial(Item::Text {
            id: "reply".into(), text: text.into(),
        })).unwrap();
        assert_eq!(chat.line_change(&chunk("first")), Some(ViewChange::Snapshot));
        chat.apply(Ev::Worked { id: "worked".into(), after: "u".into(), seconds: 5, speed: None });
        assert!(chat.view().more);
        assert_eq!(chat.line_change(&chunk("first word")), Some(ViewChange::Snapshot));
        assert!(!chat.view().more);
        assert_eq!(chat.items.first().unwrap().id(), "worked");
        assert_eq!(chat.line_change(&chunk("first word and more")), Some(ViewChange::LastReply));
    }

    #[test]
    fn a_rename_changes_the_name_alone() {
        let mut chat = Chat::new(1, "claude");
        chat.apply(Ev::Hello {
            protocol: 2,
            agent: "claude".into(),
            title: Some("Old".into()),
            guessed: false,
        });
        chat.apply(Ev::History {
            items: Vec::new(),
            more: false,
            reset: true,
        });
        chat.apply(Ev::Mode { mode: "plan".into() });
        chat.apply(Ev::Outdated);
        chat.apply(Ev::Title { title: Some("New".into()) });
        let view = chat.view();
        assert_eq!(view.title, "New");
        // Not a greeting again: its mode, its notice and its history stay.
        assert_eq!(chat.mode.as_deref(), Some("plan"));
        assert!(chat.outdated);
        assert!(chat.history_seen);
        chat.apply(Ev::Title { title: None });
        assert_eq!(chat.view().title, "");
    }

    #[test]
    fn what_is_said_while_it_works_says_whether_the_turn_took_it() {
        let note_of = |chat: &Chat, text: &str| {
            chat.view().rows.iter().rev().find_map(|row| match row {
                Row::User { text: said, note, .. } if said == text => Some(note.clone()),
                _ => None,
            })
        };
        let user = |id: &str, text: &str| Ev::Item {
            item: Item::User {
                id: id.into(),
                text: text.into(),
                attachments: Vec::new(),
            },
            partial: false,
        };
        let state = |state| Ev::State { state, since: Some(1) };
        let connected = |agent: &str| {
            let mut chat = Chat::new(1, agent);
            chat.apply(Ev::Hello {
                protocol: 2,
                agent: agent.into(),
                title: None,
                guessed: false,
            });
            chat.apply(Ev::History {
                items: Vec::new(),
                more: false,
                reset: true,
            });
            chat
        };
        // Codex steers: the turn under way takes it, and it says so, on its
        // way and once taken, after the turn too.
        let mut chat = connected("codex");
        chat.apply(state(AgentState::Idle));
        chat.sending("at rest", &[]).unwrap();
        assert_eq!(note_of(&chat, "at rest"), Some(None), "said at rest: nothing to say");
        chat.apply(state(AgentState::Working));
        chat.sending("look at the tests too", &[]).unwrap();
        assert_eq!(note_of(&chat, "look at the tests too"), Some(Some(tr("chat-said-added"))));
        chat.apply(user("u1", "look at the tests too"));
        chat.apply(state(AgentState::Idle));
        assert_eq!(note_of(&chat, "look at the tests too"), Some(Some(tr("chat-said-added"))));
        // Not taken before the turn ended: it starts one of its own.
        chat.apply(state(AgentState::Working));
        chat.sending("too late", &[]).unwrap();
        chat.apply(state(AgentState::Idle));
        assert_eq!(note_of(&chat, "too late"), Some(None));
        // Claude Code holds it till the turn ends, though it shows it at
        // once; then it is said after the turn, and nothing is said under it.
        let mut chat = connected("claude");
        chat.apply(state(AgentState::Working));
        chat.sending("and the docs", &[]).unwrap();
        chat.apply(user("sent-1", "and the docs"));
        assert_eq!(note_of(&chat, "and the docs"), Some(Some(tr("chat-said-waiting"))));
        chat.apply(state(AgentState::Blocked));
        assert_eq!(note_of(&chat, "and the docs"), Some(Some(tr("chat-said-waiting"))));
        chat.apply(state(AgentState::Idle));
        assert_eq!(note_of(&chat, "and the docs"), Some(None));
        // Not sent: only that is said.
        chat.apply(state(AgentState::Working));
        let id = chat.sending("lost", &[]).unwrap();
        chat.not_sent(&id, "gone");
        assert_eq!(note_of(&chat, "lost"), Some(None));
    }

    #[test]
    fn what_claude_did_not_get_stays_on_show_across_sessions_reconnect_and_eviction() {
        let open = |chat: &mut Chat, key: &str, items| {
            chat.apply(Ev::ClaudeState { binding: format!("claude:{key}:"), session_key: format!("claude:{key}") });
            chat.apply(Ev::Hello { protocol: 3, agent: "claude".into(), title: None, guessed: false });
            chat.apply(Ev::History { items, more: false, reset: true });
        };
        let user = |id: &str, text: &str| Item::User { id: id.into(), text: text.into(), attachments: vec![] };
        // What is on show as said here, and whether a tap sends it again.
        let shown = |chat: &Chat| -> Vec<(String, bool)> {
            chat.view().rows.iter().filter_map(|row| match row {
                Row::User { text, sending: Some(how), .. } => Some((text.clone(), *how == "failed")),
                _ => None,
            }).collect()
        };
        let all = ["private", "accepted later", "offline"].map(|text| (text.to_string(), true));
        let mut chat = Chat::new(1, "claude");
        open(&mut chat, "one", vec![user("older", "accepted later")]);
        let file = Attachment { name: "a.png".into(), image: true, path: Some("/h/a.png".into()), thumb: None };
        let refused = chat.sending("private", std::slice::from_ref(&file)).unwrap();
        chat.not_sent(&refused, "denied");
        let uncertain = chat.sending("accepted later", &[]).unwrap();
        let command = chat.sending("/clear", &[]).unwrap();
        chat.lost();
        let held = chat.sending("offline", &[]).unwrap();

        // Another session shows them as not sent, and nothing goes by itself.
        // The same words said there before do not pass for one of them.
        open(&mut chat, "two", vec![user("other", "accepted later")]);
        assert_eq!(shown(&chat), all);
        assert!(chat.take_held().is_empty());
        assert!(chat.resend(&command).is_none(), "a command under way is not shown");
        chat.apply(Ev::RemoveItems { ids: vec![command.clone()] });
        let mut chat = chat.into_pending_sends().unwrap().into_chat(1);
        open(&mut chat, "two", vec![user("other", "accepted later")]);
        assert_eq!(shown(&chat), all);
        // Its own session tells an older message from the one that arrived.
        open(&mut chat, "one", vec![user("older", "accepted later")]);
        assert_eq!(shown(&chat), all);
        open(&mut chat, "one", vec![user("older", "accepted later"), user("new", "accepted later")]);
        assert_eq!(shown(&chat), [all[0].clone(), all[2].clone()]);
        assert!(chat.take_held().is_empty());
        assert!(chat.resend(&uncertain).is_none());
        assert!(chat.resend(&command).is_none());
        assert_eq!(chat.resend(&refused), Some(("private".into(), vec![file])));
        assert_eq!(chat.resend(&held), Some(("offline".into(), vec![])));
    }

    #[test]
    fn claude_command_refusals_belong_only_to_their_session() {
        let mut chat = Chat::new(1, "claude");
        let mut commands = Vec::new();
        let mut prompt = None;
        for n in 0..=CLAUDE_SESSIONS_KEPT + 1 {
            chat.apply(Ev::ClaudeState {
                binding: format!("claude:{n}:"), session_key: format!("claude:{n}"),
            });
            chat.apply(Ev::Hello { protocol: 3, agent: "claude".into(), title: None, guessed: false });
            chat.apply(Ev::History { items: vec![], more: false, reset: true });
            commands.push(chat.sending("/review private", &[]).unwrap());
            if n == 0 {
                prompt = chat.sending("a regular prompt", &[]);
            }
        }
        let refuse = |id: &String| Ev::Refused {
            item_id: Some(id.clone()), message: "private command details".into(),
        };
        chat.apply(refuse(&commands[1])); // Still parked.
        assert!(chat.view().notice.is_none());
        chat.apply(refuse(&commands[0])); // Older than the retained sessions.
        assert!(chat.view().notice.is_none());
        // The prompt remains retryable, but its refusal belongs elsewhere.
        let prompt = prompt.unwrap();
        chat.apply(refuse(&prompt));
        assert!(chat.view().notice.is_none());
        assert!(chat.resend(&prompt).is_some());
        let current = commands.last().unwrap();
        chat.apply(refuse(current));
        assert!(chat.view().notice.unwrap().text.contains("private command details"));
        assert!(chat.resend(current).is_some());
    }

    #[test]
    fn only_the_tagged_claude_echo_can_claim_a_live_send() {
        let file = Attachment {
            name: "a.png".into(), image: true, path: Some("/h/ThinkTerm_Uploads/a.png".into()), thumb: None,
        };
        let user = |id: &str, text: &str, attachments| Item::User { id: id.into(), text: text.into(), attachments };
        let mut chat = Chat::new(1, "claude");
        let hello = || Ev::Hello { protocol: 3, agent: "claude".into(), title: None, guessed: false };
        let history = |items| Ev::History { items, more: false, reset: true };
        chat.apply(Ev::ClaudeState { binding: "claude:one:".into(), session_key: "claude:one".into() });
        chat.apply(hello());
        chat.apply(history(vec![]));
        let id = chat.sending("look", std::slice::from_ref(&file)).unwrap();
        chat.apply(Ev::item(user("terminal", "another prompt", vec![])));
        chat.apply(Ev::item(user("other", "look", vec![])));
        assert_eq!(chat.outgoing[0].id, id);
        chat.apply(Ev::Refused { item_id: Some(id.clone()), message: "denied".into() });
        assert_eq!(chat.resend(&id), Some(("look".into(), vec![file.clone()])));

        // On a replacement channel a bare caption is still not the upload.
        chat.lost();
        assert!(chat.resend(&id).is_none(), "a lost answer cannot become a queued retry");
        chat.apply(hello());
        chat.apply(history(vec![user("caption", "look", vec![])]));
        assert_eq!(chat.outgoing[0].id, id);
        assert!(matches!(chat.view().rows.last(), Some(Row::User {
            sending: Some("failed"), note: Some(warning), ..
        }) if warning == &tr("chat-submission-unconfirmed")));
        chat.reconnecting();
        chat.apply(hello());
        chat.apply(history(vec![user("received", "look", vec![file])]));
        assert!(chat.outgoing.is_empty());
        assert!(chat.take_held().is_empty());
    }

    #[test]
    fn replaying_an_old_identical_message_does_not_acknowledge_an_evicted_send() {
        let hello = || Ev::Hello { protocol: 3, agent: "pi".into(), title: None, guessed: false };
        let user = |id: &str| Item::User { id: id.into(), text: "again".into(), attachments: vec![] };
        let history = |items| Ev::History { items, more: false, reset: true };
        let mut chat = Chat::new(1, "pi");
        chat.apply(hello());
        chat.apply(history(vec![user("previous")]));
        let pending = chat.sending("again", &[]).unwrap();
        let mut chat = chat.into_pending_sends().unwrap().into_chat(1);
        chat.reconnecting();
        chat.apply(hello());
        chat.apply(history(vec![user("previous")]));
        assert!(chat.take_held().is_empty(), "a send that may have arrived is never resent automatically");
        assert_eq!(chat.outgoing[0].id, pending);
        assert!(chat.outgoing[0].failed.is_some());
        chat.apply(history(vec![user("previous"), user("received")]));
        assert!(chat.outgoing.is_empty(), "a new matching server row confirms delivery");
    }

    #[test]
    fn what_is_said_shows_at_once_and_is_held_failed_or_sent_again() {
        let sending = |view: &ChatView| -> Vec<(String, Option<&'static str>)> {
            view.rows
                .iter()
                .filter_map(|row| match row {
                    Row::User { text, sending, .. } => Some((text.clone(), *sending)),
                    _ => None,
                })
                .collect()
        };
        let state_of = |chat: &Chat, text: &str| {
            // The last row with the words: what is on its way comes last.
            sending(&chat.view()).into_iter().rev().find(|(said, _)| said == text).map(|(_, state)| state)
        };
        let hello = |guessed: bool| Ev::Hello {
            protocol: 2,
            agent: "codex".into(),
            title: None,
            guessed,
        };
        let user = |id: &str, text: &str| Item::User {
            id: id.into(),
            text: text.into(),
            attachments: Vec::new(),
        };
        let history = |items: Vec<Item>| Ev::History { items, more: false, reset: true };
        let mut chat = Chat::new(1, "codex");
        // Said while it connects: on show at once, held, and sent once it is
        // greeted and has sent its history.
        let early = chat.sending("hi", &[]).unwrap();
        assert!(chat.view().can_send);
        assert_eq!(state_of(&chat, "hi"), Some(Some("sending")));
        assert!(chat.take_held().is_empty(), "not connected yet");
        chat.apply(hello(false));
        assert!(chat.take_held().is_empty(), "its history first");
        chat.apply(history(vec![user("u0", "yes")]));
        let held = chat.take_held();
        assert_eq!(held.iter().map(|(id, text, _)| (id.as_str(), text.as_str())).collect::<Vec<_>>(), [(early.as_str(), "hi")]);
        assert!(chat.take_held().is_empty(), "sent once");
        chat.sent_as(Some(early.clone()));
        // The agent takes it: one row, under the id it was shown with.
        chat.apply(Ev::Item { item: user("u1", "hi"), partial: false });
        let view = chat.view();
        assert_eq!(state_of(&chat, "hi"), Some(None));
        assert!(matches!(&view.rows[1], Row::User { id, .. } if *id == early));

        // Refused just after it went: not sent, and a tap sends it again.
        let refused = chat.sending("again", &[]).unwrap();
        chat.sent_as(Some(refused.clone()));
        chat.apply(Ev::Refused { message: "busy".into(), item_id: None });
        assert_eq!(state_of(&chat, "again"), Some(Some("failed")));
        assert_eq!(chat.resend(&refused).map(|(text, _)| text), Some("again".to_string()));
        assert_eq!(state_of(&chat, "again"), Some(Some("sending")));
        assert!(chat.resend(&refused).is_none(), "only what failed");
        // A refusal of something else marks nothing: another op, or the
        // older history asked for just before.
        chat.sent_as(None);
        chat.apply(Ev::Refused { message: "nothing is running".into(), item_id: None });
        chat.sent_as(Some(refused.clone()));
        chat.loading_older = true;
        chat.apply(Ev::Refused { message: "no older history".into(), item_id: None });
        assert_eq!(state_of(&chat, "again"), Some(Some("sending")));

        // A bridge that shows what was said at once, then refuses it: back
        // as not sent, the item it showed gone.
        let shown = chat.sending("look here", &[]).unwrap();
        chat.sent_as(Some(shown.clone()));
        chat.apply(Ev::Item { item: user("sent-1", "look here"), partial: false });
        assert_eq!(state_of(&chat, "look here"), Some(None));
        chat.apply(Ev::Refused { message: "dropped".into(), item_id: None });
        assert_eq!(state_of(&chat, "look here"), Some(Some("failed")));
        assert!(!chat.items.iter().any(|item| item.id() == "sent-1"));

        // Cut off: what went is not sure to have arrived; what is said
        // meanwhile is held, and goes once it is back.
        chat.lost();
        let cut = chat.sending("while cut off", &[]).unwrap();
        assert_eq!(state_of(&chat, "again"), Some(Some("failed")));
        assert_eq!(state_of(&chat, "while cut off"), Some(Some("sending")));
        chat.reconnecting();
        chat.apply(hello(false));
        // The history it sends again: an old "yes" takes nothing said now,
        // and a line typed in the terminal takes nothing held.
        let said_yes = chat.sending("yes", &[]).unwrap();
        chat.not_sent(&said_yes, "the connection dropped");
        chat.apply(history(vec![user("u0", "yes"), user("u1", "hi"), user("t1", "from the terminal")]));
        assert_eq!(state_of(&chat, "yes"), Some(Some("failed")), "the old yes is not it");
        assert_eq!(chat.take_held().iter().map(|(id, ..)| id.clone()).collect::<Vec<_>>(), [cut.clone()]);
        chat.sent_as(Some(cut));
        // What arrived after all is taken from the history, even failed.
        chat.reconnecting();
        chat.apply(hello(false));
        chat.apply(history(vec![user("u0", "yes"), user("u1", "hi"), user("u2", "again")]));
        assert_eq!(state_of(&chat, "again"), Some(None));
        // A resend while it is not connected is held again.
        chat.lost();
        assert!(chat.resend(&said_yes).is_none());
        assert_eq!(state_of(&chat, "yes"), Some(Some("sending")));
        // Greeted in a conversation picked among several: what is held is
        // not sent there by itself.
        chat.reconnecting();
        chat.apply(hello(true));
        chat.apply(history(Vec::new()));
        assert!(chat.take_held().is_empty());
        assert_eq!(state_of(&chat, "yes"), Some(Some("failed")));
        // It stopped for good: all of it is marked, held or not.
        let last = chat.sending("last", &[]).unwrap();
        chat.hold(&last);
        chat.ended(false, "the channel closed");
        assert_eq!(state_of(&chat, "last"), Some(Some("failed")));
        assert!(chat.take_held().is_empty());

        // A card the person can act on keeps what is held for after it.
        let mut chat = Chat::new(1, "claude");
        chat.sending("later", &[]).unwrap();
        chat.line(r#"{"ev":"error","need":"pi_restart","message":"not running","can_load":true}"#);
        assert_eq!(state_of(&chat, "later"), Some(Some("sending")));

        // A command shows no row; one typed while not connected goes back
        // to the field. A path or a dollar sign at the start is words.
        let mut chat = Chat::new(1, "codex");
        assert!(chat.sending("/compact", &[]).is_none());
        chat.command_not_sent("/compact");
        assert_eq!(chat.view().notice.and_then(|notice| notice.kept), Some("/compact".to_string()));
        assert!(chat.sending("/etc/hosts is wrong", &[]).is_some());
        assert!(chat.sending("$HOME is unset", &[]).is_some());
    }

    #[test]
    fn opening_or_failing_a_chat_does_not_mean_its_history_was_shown() {
        let mut chat = Chat::new(7, "pi");
        let hello = || Ev::Hello { protocol: 3, agent: "pi".into(), title: None, guessed: false };
        chat.apply(hello());
        assert!(!chat.history_ready());
        chat.ended(true, "bridge missing");
        assert!(!chat.history_ready());
        chat.reconnecting();
        chat.apply(hello());
        chat.apply(Ev::History { items: vec![], more: false, reset: true });
        assert!(chat.history_ready());
        chat.apply(Ev::Hello { protocol: 3, agent: "pi".into(), title: Some("new title".into()), guessed: false });
        assert!(chat.history_ready());
        assert!(!chat.history_seen, "sending still waits for the history after a greeting");
        chat.lost();
        assert!(!chat.history_ready());
    }

    #[test]
    fn a_chat_cut_off_says_it_reconnects_and_keeps_what_it_held() {
        let mut chat = Chat::new(1, "pi");
        chat.apply(Ev::Hello {
            protocol: 2,
            agent: "pi".into(),
            title: None,
            guessed: false,
        });
        chat.apply(Ev::History {
            items: vec![Item::Text {
                id: "a".into(),
                text: "hi".into(),
            }],
            more: false,
            reset: true,
        });
        chat.lost();
        assert!(chat.reconnects());
        let view = chat.view();
        assert_eq!(view.state, "connecting");
        assert_eq!(view.state_label, tr("chat-reconnecting"));
        // What is said meanwhile is held, and goes once it is back.
        assert!(view.problem.is_none() && view.can_send);
        assert_eq!(view.rows.len(), 1, "what it held stays on show");
        // A channel opened anew still says so, until its bridge greets.
        chat.reconnecting();
        assert_eq!(chat.view().state_label, tr("chat-reconnecting"));
        chat.apply(Ev::Hello {
            protocol: 2,
            agent: "pi".into(),
            title: None,
            guessed: false,
        });
        // Greeted, its history to come: still reconnecting, said at the end.
        let view = chat.view();
        assert_eq!((view.state, view.state_label.as_str()), ("connecting", tr("chat-reconnecting").as_str()));
        assert_eq!(view.busy, Some(tr("chat-reconnecting")));
        chat.apply(Ev::History {
            items: Vec::new(),
            more: false,
            reset: true,
        });
        assert_eq!(chat.view().state, "idle");
        assert!(!chat.reconnects());
        // Cut off for good: said so, with a way to try again.
        chat.ended(false, "gone");
        assert_eq!(chat.view().problem.and_then(|p| p.action).map(|a| a.id), Some("retry"));
    }

    #[test]
    fn plan_limits_say_how_much_is_used_and_when_it_starts_over() {
        let limit = |kind: &str, percent: f64, resets_at: Option<u64>| crate::UsageLimit {
            kind: kind.into(),
            percent,
            resets_at,
        };
        let soon = now() + 2 * 3600 + 13 * 60 + 30;
        let view = limit_view(&limit("five_hour", 23.4, Some(soon)));
        assert_eq!(view.label, tr("chat-context-limit-five-hour"));
        let mut args = FluentArgs::new();
        args.set("percent", "23%");
        args.set("time", duration_words(2 * 3600 + 13 * 60 + 30));
        assert_eq!(view.value, tr_args("chat-context-limit-used", &args));
        // Days off; one past, or never said: how much alone.
        assert!(limit_view(&limit("seven_day", 41.0, Some(now() + 3 * 86_400 + 4 * 3600 + 60))).value.contains(&duration_words(3 * 86_400 + 4 * 3600)));
        let mut args = FluentArgs::new();
        args.set("percent", "100%");
        assert_eq!(limit_view(&limit("seven_day", 100.0, Some(5))).value, tr_args("chat-context-limit-used-alone", &args));
        assert_eq!(limit_view(&limit("spend_limit", 1.0, None)).label, "Spend limit");
        // The bar, and its colour by how much is used.
        let bar = |percent: f64| {
            let view = limit_view(&limit("five_hour", percent, None));
            (view.fill, view.level)
        };
        assert_eq!(bar(23.4), (0.234, "ok"));
        assert_eq!(bar(70.0), (0.7, "high"));
        assert_eq!(bar(90.0), (0.9, "full"));
        assert_eq!(bar(140.0), (1.0, "full"));
        assert_eq!(bar(f64::NAN), (0.0, "ok"));
        // In the sheet, from the agent's context.
        let mut chat = Chat::new(1, "claude");
        chat.apply(Ev::Context {
            context: ContextInfo {
                used: Some(1000),
                window: Some(200_000),
                limits: vec![limit("five_hour", 10.0, None)],
                ..Default::default()
            },
        });
        let context = chat.view().context.unwrap();
        assert_eq!((context.limits_heading, context.limits.len()), (tr("chat-context-limits"), 1));
    }

    #[test]
    fn what_is_on_its_way_shows_as_busy_till_the_turn_begins() {
        let mut chat = Chat::new(1, "claude");
        // Greeted, nothing said before come yet: on its way, not empty.
        chat.apply(Ev::Hello {
            protocol: 2,
            agent: "claude".into(),
            title: None,
            guessed: false,
        });
        chat.apply(Ev::State {
            state: AgentState::Idle,
            since: None,
        });
        let view = chat.view();
        assert_eq!(view.state, "connecting");
        assert_eq!(view.busy, None, "nothing on show: the empty chat's own wait");
        chat.apply(Ev::History {
            items: Vec::new(),
            more: false,
            reset: true,
        });
        assert_eq!(chat.view().busy, None, "at rest");
        // Said, and on its way.
        let id = chat.sending("hi", &[]).unwrap();
        chat.sent_as(Some(id));
        assert_eq!(chat.view().busy, Some(tr("chat-writing")));
        // Taken (as Claude shows it at once), its turn not begun: still.
        chat.apply(Ev::Item {
            item: Item::User {
                id: "sent-1".into(),
                text: "hi".into(),
                attachments: Vec::new(),
            },
            partial: false,
        });
        assert_eq!(chat.view().busy, Some(tr("chat-writing")));
        // The turn, and its end: at rest again.
        chat.apply(Ev::State {
            state: AgentState::Working,
            since: Some(7),
        });
        let view = chat.view();
        assert_eq!((view.busy, view.since), (Some(tr("chat-writing")), Some(7)));
        chat.apply(Ev::State {
            state: AgentState::Idle,
            since: None,
        });
        assert_eq!(chat.view().busy, None);
        // Taken long ago with no turn come of it: not waited on for good.
        let id = chat.sending("again", &[]).unwrap();
        chat.sent_as(Some(id));
        chat.apply(Ev::Item {
            item: Item::User {
                id: "sent-2".into(),
                text: "again".into(),
                attachments: Vec::new(),
            },
            partial: false,
        });
        chat.taken_at = Some(now() - TURN_COMING_MOST);
        assert_eq!(chat.view().busy, None);
        // Cut off with the conversation on show: said at its end, with no
        // time of a turn before.
        chat.apply(Ev::State {
            state: AgentState::Working,
            since: Some(9),
        });
        chat.lost();
        let view = chat.view();
        assert_eq!((view.busy, view.since), (Some(tr("chat-reconnecting")), None));
    }

    #[test]
    fn upload_ids_are_hidden_only_on_attachment_cards() {
        let name = "tt-0123456789abcdef0123456789abcdef-family-trip.jpg";
        let path = format!("/home/me/ThinkTerm_Uploads/{name}");
        let (_, files) = uploads_named(&path);
        assert_eq!(files[0].name, "family-trip.jpg");
        assert_eq!(files[0].path.as_deref(), Some(path.as_str()));
        assert_eq!(file_name(&path), name);
        assert_eq!(attachment_label(name, Some(&format!("/work/{name}"))), name);
        assert_eq!(attachment_label("custom.jpg", Some(&path)), "custom.jpg");
    }

    #[test]
    fn files_sent_are_shown_beside_what_was_said() {
        let mut chat = Chat::new(1, "codex");
        chat.apply(Ev::Hello {
            protocol: 1,
            agent: "codex".into(),
            title: None,
            guessed: false,
        });
        assert!(!chat.view().can_attach, "an older bridge drops them");
        chat.apply(Ev::Hello {
            protocol: crate::PROTOCOL,
            agent: "codex".into(),
            title: None,
            guessed: false,
        });
        assert!(chat.view().can_attach);
        chat.apply(Ev::Item {
            item: Item::User {
                id: "u".into(),
                text: "look at these\n/home/me/ThinkTerm_Uploads/report.pdf\n'/home/me/ThinkTerm_Uploads/Photo 1.jpg'".into(),
                attachments: vec![Attachment {
                    name: "shot.png".into(),
                    image: true,
                    path: Some("/home/me/ThinkTerm_Uploads/shot.png".into()),
                    thumb: Some("AAAA".into()),
                }],
            },
            partial: false,
        });
        let view = chat.view();
        let Row::User { text, attachments, .. } = &view.rows[0] else {
            panic!("not a user row: {:?}", view.rows[0]);
        };
        assert_eq!(text, "look at these");
        let shown: Vec<_> = attachments.iter().map(|a| (a.name.as_str(), a.image, a.picture.clone())).collect();
        assert_eq!(
            shown,
            [
                ("shot.png", true, Some("u#0".to_string())),
                ("report.pdf", false, None),
                ("Photo 1.jpg", true, None)
            ]
        );
        // Its small picture goes once, by that key, not in the view.
        assert_eq!(chat.new_pictures(), [("u#0".to_string(), "AAAA".to_string())]);
        assert!(chat.new_pictures().is_empty());
        // A path said in passing is not taken for a file sent.
        assert_eq!(uploads_named("see /etc/hosts").0, "see /etc/hosts");
        // Windows' are known too, wherever the phone is.
        let (text, files) = uploads_named("this\nC:\\Users\\me\\ThinkTerm_Uploads\\Photo 1.jpg");
        assert_eq!((text.as_str(), files.len()), ("this", 1));
        assert_eq!(
            (files[0].name.as_str(), files[0].image),
            ("Photo 1.jpg", true)
        );
    }

    #[test]
    fn the_model_button_says_what_is_in_use_and_offers_the_rest() {
        let mut chat = Chat::new(1, "codex");
        assert!(chat.view().model.is_none(), "until the agent says");
        chat.apply(Ev::Models {
            current: Some("gpt-5.5".into()),
            effort: Some("high".into()),
            models: vec![
                ModelChoice {
                    id: "gpt-5.5".into(),
                    name: "GPT-5.5".into(),
                    efforts: vec!["low".into(), "high".into()],
                    description: String::new(),
                },
                ModelChoice {
                    id: "mini".into(),
                    name: String::new(),
                    efforts: vec![],
                    description: String::new(),
                },
            ],
        });
        let model = chat.view().model.unwrap();
        assert_eq!(model.label, format!("GPT-5.5 · {}", tr("chat-effort-high")));
        // An agent with a permission mode says it after them.
        chat.apply(Ev::Mode { mode: "auto".into() });
        assert_eq!(
            chat.view().model.unwrap().label,
            format!("GPT-5.5 · {} · {}", tr("chat-effort-high"), tr("chat-mode-auto"))
        );
        // Greeted again (the agent started again in the pane): its mode is
        // not known until it says it.
        chat.apply(Ev::Hello {
            agent: chat.agent.clone(),
            title: None,
            guessed: false,
            protocol: crate::PROTOCOL,
        });
        assert_eq!(chat.view().model.unwrap().label, format!("GPT-5.5 · {}", tr("chat-effort-high")));
        let models: Vec<_> = model.models.iter().map(|m| (m.id.as_str(), m.label.as_str(), m.current)).collect();
        assert_eq!(models, [("gpt-5.5", "GPT-5.5", true), ("mini", "mini", false)]);
        // Each model opens on its own efforts; the one in use is marked.
        let efforts: Vec<_> = model.models[0].efforts.iter().map(|e| (e.id.as_str(), e.current)).collect();
        assert_eq!(efforts, [("low", false), ("high", true)]);
        assert!(model.models[1].efforts.is_empty(), "picked as it is");

        // One the list does not have is shown all the same.
        chat.apply(Ev::Models {
            current: Some("custom".into()),
            effort: None,
            models: vec![],
        });
        let model = chat.view().model.unwrap();
        assert_eq!(model.label, "custom");
        assert!(model.models[0].current && model.models[0].efforts.is_empty());
    }

    #[test]
    fn the_field_offers_the_agents_commands_and_the_model_menu() {
        let mut chat = Chat::new(1, "pi");
        assert!(chat.view().commands.is_empty());
        chat.apply(Ev::Commands {
            commands: vec![
                CommandInfo {
                    name: "/compact".into(),
                    description: "Compact the context".into(),
                    args: None,
                    kind: None,
                },
                CommandInfo {
                    name: "/name".into(),
                    description: "Name the session".into(),
                    args: Some("<name>".into()),
                    kind: Some(CommandKind::Command),
                },
                CommandInfo {
                    name: "/fix-tests".into(),
                    description: "Fix what fails".into(),
                    args: Some(String::new()),
                    kind: Some(CommandKind::Prompt),
                },
                // An older extension says no kind: its name tells.
                CommandInfo {
                    name: "/skill:review".into(),
                    description: "Review".into(),
                    args: Some(String::new()),
                    kind: None,
                },
            ],
        });
        chat.apply(Ev::Models {
            current: Some("m".into()),
            effort: None,
            models: vec![],
        });
        let names: Vec<_> = chat.view().commands.iter().map(|c| (c.name.clone(), c.here, c.args.is_some(), c.kind)).collect();
        assert_eq!(
            names,
            [
                ("/skill:review".to_string(), None, true, "skill"),
                ("/model".to_string(), Some("model"), false, "command"),
                ("/compact".to_string(), None, false, "command"),
                ("/name".to_string(), None, true, "command"),
                ("/fix-tests".to_string(), None, true, "prompt"),
            ]
        );
        let groups: Vec<_> = chat.view().commands.iter().map(|c| c.group.clone()).collect();
        assert!(groups[0] != groups[1] && groups[1] == groups[3] && groups[3] != groups[4], "{groups:?}");
    }

    #[test]
    fn claude_keeps_unavailable_commands_for_editing_and_does_not_rewrite_paths() {
        let mut chat = Chat::new(1, "claude");
        chat.apply(Ev::Commands {
            commands: vec![CommandInfo {
                name: "/clear".into(),
                description: String::new(),
                args: None,
                kind: Some(CommandKind::Command),
            }],
        });
        for _ in 0..2 {
            assert_eq!(chat.prepare_send("/comit it".into(), &[]), None);
            let notice = chat.view().notice.unwrap();
            assert_eq!(notice.kept.as_deref(), Some("/comit it"));
            assert!(notice.text.contains("/comit"));
        }
        for text in ["/clear", "/model opus", "/usr/bin/x is missing", "  text /clear", "\u{200b} /mine"] {
            assert_eq!(chat.prepare_send(text.into(), &[]).as_deref(), Some(text));
        }
    }

    #[test]
    fn a_claude_attachment_has_the_same_visible_caption_when_held_and_sent() {
        let files = [Attachment {
            name: "a.png".into(),
            image: true,
            path: Some("/h/ThinkTerm_Uploads/a.png".into()),
            thumb: None,
        }];
        let mut chat = Chat::new(1, "claude");
        let caption = chat.prepare_send("  ".into(), &files).unwrap();
        assert_eq!(caption, tr("chat-claude-attachments"));
        let id = chat.sending(&caption, &files).unwrap();
        assert!(chat.view().rows.iter().any(|row| {
            matches!(row, Row::User { text, attachments, .. } if text == &caption && attachments.len() == 1)
        }));
        chat.apply(Ev::Hello { protocol: 3, agent: "claude".into(), title: None, guessed: false });
        chat.apply(Ev::History { items: vec![], more: false, reset: true });
        let held = chat.take_held();
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].0, id);
        assert_eq!(held[0].1, caption);
        for text in ["look", "/clear"] {
            assert_eq!(chat.prepare_send(text.into(), &files).as_deref(), Some(text));
        }
        for agent in ["codex", "pi", "opencode", "soul"] {
            assert_eq!(Chat::new(1, agent).prepare_send(String::new(), &files).as_deref(), Some(""));
        }
    }

    #[test]
    fn a_command_only_the_terminal_takes_is_refused_here() {
        let mut chat = Chat::new(1, "codex");
        // Nothing said of what it takes: everything goes.
        assert!(chat.may_send("/goal ship it"));
        chat.apply(Ev::Commands {
            commands: vec![CommandInfo {
                name: "/compact".into(),
                description: String::new(),
                args: None,
                kind: Some(CommandKind::Command),
            }],
        });
        assert!(chat.may_send("/compact"));
        assert!(chat.may_send("/model"));
        assert!(chat.may_send("please look at /usr/bin/env"));
        assert!(chat.may_send("/usr/bin/env is missing"));
        assert!(chat.may_send("$review this"));
        assert!(chat.view().notice.is_none());
        // Codex's own take only `/thinking`'s Pi.
        assert!(!chat.may_send("/thinking high"));
        // Matched as the bridge matches: `/COMPACT` would reach the model.
        assert!(!chat.may_send("/COMPACT"));
        assert!(!chat.may_send("/goal ship it"));
        let notice = chat.view().notice.unwrap();
        assert!(notice.text.contains("/goal"));
        assert_eq!(notice.kept.as_deref(), Some("/goal ship it"), "given back to the field");
        // Sent again as it is: words (`/tmp is full` is no command).
        assert!(!chat.may_send("/tmp is full"));
        assert!(chat.may_send("/tmp is full"));
        // Only right after: refused once more.
        assert!(!chat.may_send("/tmp is full"));
    }

    #[test]
    fn opencode_takes_summarize_and_pi_thinking_unlisted() {
        let compact = CommandInfo {
            name: "/compact".into(),
            description: String::new(),
            args: None,
            kind: Some(CommandKind::Command),
        };
        let mut opencode = Chat::new(1, "opencode");
        opencode.apply(Ev::Commands {
            commands: vec![compact.clone()],
        });
        assert!(opencode.may_send("/summarize"));
        let mut pi = Chat::new(2, "pi");
        pi.apply(Ev::Commands { commands: vec![compact] });
        assert!(pi.may_send("/thinking high"));
    }

    #[test]
    fn a_reload_refused_is_not_told_as_done() {
        let mut chat = Chat::new(1, "pi");
        chat.line(r#"{"ev":"hello","protocol":3,"agent":"pi"}"#);
        chat.reload_sent();
        chat.line(r#"{"ev":"refused","message":"/reload waits until Pi is done (or stopped)"}"#);
        let refused = chat.view().notice.unwrap().seq;
        // A rename's greeting, later.
        chat.line(r#"{"ev":"hello","protocol":3,"agent":"pi","title":"x"}"#);
        assert_eq!(chat.view().notice.unwrap().seq, refused, "no reload told");
    }

    #[test]
    fn a_reply_still_written_shows_once_the_channel_ends() {
        let mut chat = Chat::new(1, "pi");
        chat.line(r#"{"ev":"hello","protocol":3,"agent":"pi"}"#);
        chat.line(r#"{"ev":"state","state":"working"}"#);
        chat.line(r#"{"ev":"item","item":{"kind":"text","id":"t1","text":"half"},"partial":true}"#);
        assert_eq!(chat.view().writing, vec!["t1".to_string()]);
        chat.ended(false, "gone");
        assert!(chat.view().writing.is_empty());
        // A last flush after the turn ended is the reply whole.
        let mut late = Chat::new(1, "codex");
        late.line(r#"{"ev":"hello","protocol":3,"agent":"codex"}"#);
        late.line(r#"{"ev":"state","state":"idle"}"#);
        late.line(r#"{"ev":"item","item":{"kind":"text","id":"t2","text":"cut"},"partial":true}"#);
        assert!(late.view().writing.is_empty());
    }

    #[test]
    fn a_reload_sent_is_told_once_the_agent_greets_again() {
        let mut chat = Chat::new(1, "pi");
        chat.line(r#"{"ev":"hello","protocol":3,"agent":"pi"}"#);
        chat.apply(Ev::Commands {
            commands: vec![CommandInfo {
                name: "/reload".into(),
                description: String::new(),
                args: None,
                kind: Some(CommandKind::Command),
            }],
        });
        assert!(chat.may_send("/reload"));
        assert!(chat.view().notice.is_none());
        chat.line(r#"{"ev":"hello","protocol":3,"agent":"pi"}"#);
        let told = chat.view().notice.unwrap();
        // Once.
        chat.line(r#"{"ev":"hello","protocol":3,"agent":"pi"}"#);
        assert_eq!(chat.view().notice.unwrap().seq, told.seq);
    }

    #[test]
    fn the_last_reply_of_a_turn_can_be_copied_whole() {
        let mut chat = Chat::new(1, "pi");
        chat.line(r#"{"ev":"hello","protocol":3,"agent":"pi"}"#);
        chat.apply(Ev::History {
            items: vec![
                Item::User { id: "u1".into(), text: "hi".into(), attachments: vec![] },
                Item::Text { id: "t1".into(), text: "first **part**".into() },
                Item::Text { id: "t2".into(), text: "the answer".into() },
                Item::User { id: "u2".into(), text: "more".into(), attachments: vec![] },
                Item::Text { id: "t3".into(), text: "still going".into() },
            ],
            more: false,
            reset: true,
        });
        chat.apply(Ev::State { state: AgentState::Working, since: None });
        let copies = |chat: &Chat| -> Vec<Option<String>> {
            chat.view()
                .rows
                .into_iter()
                .filter_map(|row| match row {
                    Row::Text { copy, .. } => Some(copy),
                    _ => None,
                })
                .collect()
        };
        assert_eq!(copies(&chat), [None, Some("the answer".to_string()), None]);
        chat.apply(Ev::State { state: AgentState::Idle, since: None });
        assert_eq!(copies(&chat), [None, Some("the answer".to_string()), Some("still going".to_string())]);
    }

    #[test]
    fn an_agent_started_before_the_extension_is_offered_to_load_it() {
        let mut chat = Chat::new(1, "pi");
        chat.line(r#"{"ev":"error","need":"pi_restart","message":"not running","can_load":true}"#);
        let problem = chat.view().problem.unwrap();
        assert_eq!(problem.action.map(|a| a.id), Some("load"));
        // An older bridge cannot: the person is told what to type.
        chat.reconnecting();
        chat.line(r#"{"ev":"error","need":"pi_restart","message":"not running"}"#);
        assert_eq!(chat.view().problem.unwrap().action.map(|a| a.id), Some("retry"));

        // Running an older extension: said over the field until a greeting
        // of one that is current.
        chat.reconnecting();
        chat.line(r#"{"ev":"hello","protocol":2,"agent":"pi"}"#);
        chat.line(r#"{"ev":"outdated"}"#);
        assert_eq!(chat.view().outdated.map(|o| o.action.id), Some("load"));
        chat.line(r#"{"ev":"hello","protocol":3,"agent":"pi"}"#);
        assert!(chat.view().outdated.is_none());
    }

    #[test]
    fn the_context_says_how_full_and_of_what() {
        let mut chat = Chat::new(1, "pi");
        assert!(chat.view().context.is_none(), "no ring until the agent says");
        chat.apply(Ev::Commands {
            commands: vec![CommandInfo {
                name: "/compact".into(),
                description: String::new(),
                args: None,
                kind: None,
            }],
        });
        chat.apply(Ev::Context {
            context: ContextInfo {
                used: Some(50_000),
                window: Some(200_000),
                parts: vec![
                    crate::ContextPart { kind: PartKind::User, tokens: 10_000 },
                    crate::ContextPart { kind: PartKind::System, tokens: 40_000 },
                ],
                compacts_at: Some(183_616),
                totals: crate::Usage {
                    input: Some(1_234_567),
                    output: Some(950),
                    cost: Some(0.4251),
                    ..Default::default()
                },
                limits: Vec::new(),
            },
        });
        let view = chat.view().context.unwrap();
        assert_eq!(view.fill, Some(0.25));
        assert_eq!(view.percent, "25%");
        assert_eq!(view.level, "ok");
        let parts: Vec<_> = view.parts.iter().map(|p| (p.kind, p.amount.as_str(), p.percent.as_str())).collect();
        assert_eq!(parts, [("system", "40k", "20%"), ("user", "10k", "5%"), ("free", "150k", "75%")]);
        assert!(view.compacts_at.unwrap().contains("92%"));
        let totals: Vec<_> = view.totals.iter().map(|s| s.value.as_str()).collect();
        assert_eq!(totals, ["1.2M", "950", "$0.43"]);
        assert!(view.compact.is_some());
        assert_eq!(token_count(1_200), "1.2k");
        assert_eq!(token_count(74_100), "74k");
        assert_eq!(token_count(999_999), "1M");
        assert_eq!(percent_of(0.001), "<1%");
    }

    #[test]
    fn a_fold_holds_what_it_shows_only_while_open() {
        let mut chat = Chat::new(1, "pi");
        chat.apply(Ev::Item {
            item: Item::Command {
                id: "c".into(),
                command: "make".into(),
                status: Status::Done,
                output: "built".into(),
                exit: Some(0),
                looks: vec![],
                pictures: Vec::new(),
            },
            partial: false,
        });
        let closed = |chat: &Chat| match &chat.view().rows[0] {
            Row::Fold { can_open, body, open, .. } => (*can_open, body.is_some(), *open),
            other => panic!("not a fold: {other:?}"),
        };
        assert_eq!(closed(&chat), (true, false, false));
        chat.toggle("c");
        assert_eq!(closed(&chat), (true, true, true));
        match &chat.view().rows[0] {
            Row::Fold {
                body: Some(FoldBody::Output { text }),
                ..
            } => assert_eq!(text, "$ make\nbuilt"),
            other => panic!("no output: {other:?}"),
        }
    }

    #[test]
    fn a_greeting_on_the_channel_is_not_a_line() {
        let mut chat = Chat::new(1, "codex");
        assert!(!chat.line("Welcome to Ubuntu"));
        assert!(chat.line(r#"{"ev":"state","state":"idle"}"#));
    }

    #[test]
    fn diffs_keep_their_lines_without_headers() {
        let files = diff_files(&[FileEdit {
            path: "a.rs".into(),
            added: 1,
            removed: 1,
            diff: "--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-old\n+new\n same".into(),
        }]);
        let kinds: Vec<_> = files[0].lines.iter().map(|l| (l.t, l.s.as_str())).collect();
        assert_eq!(kinds, [("hunk", "@@ -1 +1 @@"), ("del", "old"), ("add", "new"), ("ctx", "same")]);
        // Made up from what was written: no hunk to show, and a written
        // `++i;` is a line of the file.
        let files = diff_files(&[FileEdit {
            path: "b.c".into(),
            added: 2,
            removed: 0,
            diff: "@@\n+++i;\n+--j;".into(),
        }]);
        let kinds: Vec<_> = files[0].lines.iter().map(|l| (l.t, l.s.as_str())).collect();
        assert_eq!(kinds, [("add", "++i;"), ("add", "--j;")]);
    }

    /// Who lets a change be made reads it in the chat: one that is not all
    /// there says so.
    #[test]
    fn a_change_that_is_not_shown_whole_says_so() {
        let edit = |added: usize, diff: String| FileEdit {
            path: "a.rs".into(),
            added: added as u32,
            removed: 0,
            diff,
        };
        let of = |lines: usize| format!("@@\n{}", "+x\n".repeat(lines));
        // How many lines each shows, and whether it says that it goes on.
        let shown = |files: &[FileEdit]| -> Vec<(usize, bool)> {
            diff_files(files)
                .iter()
                .map(|file| {
                    let more = file.lines.iter().filter(|line| line.s == "…").count();
                    assert!(more == 0 || (more == 1 && file.lines.last().unwrap().t == "ctx"));
                    (file.lines.len() - more, more == 1)
                })
                .collect()
        };
        assert_eq!(
            shown(&[edit(DIFF_LINES, of(DIFF_LINES))]),
            [(DIFF_LINES, false)]
        );
        assert_eq!(
            shown(&[edit(DIFF_LINES + 1, of(DIFF_LINES + 1))]),
            [(DIFF_LINES, true)]
        );
        // The files after that are there by their names.
        assert_eq!(
            shown(&[
                edit(DIFF_LINES - 1, of(DIFF_LINES - 1)),
                edit(2, of(2)),
                edit(1, of(1)),
                edit(0, String::new())
            ]),
            [(DIFF_LINES - 1, false), (1, true), (0, true), (0, false)]
        );
        // The bridge told less of it than there is, and said so or did not.
        assert_eq!(shown(&[edit(3, of(2))]), [(2, true)]);
        assert_eq!(shown(&[edit(3, of(2) + "…")]), [(2, true)]);
        assert_eq!(shown(&[edit(1, "@@\n+x\n…".into())]), [(1, true)]);
        assert_eq!(shown(&[edit(3, String::new())]), [(0, true)]);
        // A line of the file's own that reads so does not say it.
        let files = [edit(3, "@@\n+x\n+…".into())];
        let told = &diff_files(&files)[0].lines;
        let told: Vec<_> = told.iter().map(|l| (l.t, l.s.as_str())).collect();
        assert_eq!(told, [("add", "x"), ("add", "…"), ("ctx", "…")]);
    }

    #[test]
    fn approval_directories_keep_the_drive_and_account() {
        for dir in [r"C:\Users\Alice\src", r"D:\Users\Bob\src", "/Users/me/src"] {
            let ask = Ask {
                id: "1".into(),
                kind: AskKind::Command,
                network_access: false,
                cancel_turn: false,
                body: "pwd".into(),
                reason: None,
                cwd: Some(dir.into()),
                choices: vec![Choice::Decline],
                questions: vec![],
            };
            assert!(ask_view(&ask).place.unwrap().contains(dir));
        }
    }

    #[test]
    fn commands_and_file_names_are_shortened() {
        assert_eq!(short_command("cargo test\n--nocapture"), "cargo test…");
        assert_eq!(file_name("src/view.rs"), "view.rs");
    }

    fn picture(path: &str, thumb: Option<&str>) -> Attachment {
        Attachment {
            name: file_name(path),
            image: true,
            path: Some(path.into()),
            thumb: thumb.map(str::to_string),
        }
    }

    fn read_item(id: &str, path: &str, pictures: Vec<Attachment>) -> Item {
        Item::Command {
            id: id.into(),
            command: format!("read {path}"),
            status: Status::Done,
            output: String::new(),
            exit: None,
            looks: vec![Look {
                kind: LookKind::Read,
                target: path.into(),
                path: None,
            }],
            pictures,
        }
    }

    #[test]
    fn pictures_a_call_looked_at_show_under_its_line() {
        let mut chat = Chat::new(1, "claude");
        chat.apply(Ev::History {
            items: vec![
                read_item("r1", "shot.png", vec![picture("/w/shot.png", Some("AAAA"))]),
                read_item("r2", "src/main.rs", Vec::new()),
            ],
            more: false,
            reset: true,
        });
        let view = chat.view();
        let Row::Fold { icon: "look", pictures, .. } = &view.rows[0] else {
            panic!("not a look: {:?}", view.rows);
        };
        let shown: Vec<_> = pictures.iter().map(|p| (p.picture.clone(), p.path.clone())).collect();
        assert_eq!(shown, [(Some("r1#0".to_string()), Some("/w/shot.png".to_string()))]);
        assert_eq!(chat.new_pictures(), [("r1#0".to_string(), "AAAA".to_string())]);

        // Open, its lines say which file each opens: a read one, not a search.
        chat.toggle("r1");
        let view = chat.view();
        let Row::Fold { body: Some(FoldBody::List { lines, paths }), .. } = &view.rows[0] else {
            panic!("not open: {:?}", view.rows);
        };
        assert_eq!(lines, &["shot.png", "src/main.rs"]);
        assert_eq!(paths, &["shot.png", "src/main.rs"]);
        chat.toggle("r1");

        // A tool's picture (a screenshot), and a group of several things
        // done, which shows its folds' pictures while closed.
        chat.apply(Ev::item(Item::Tool {
            id: "t1".into(),
            name: "browser.screenshot".into(),
            detail: String::new(),
            status: Status::Done,
            pictures: vec![picture("/s/a.png", Some("BBBB")), picture("/s/b.png", None)],
        }));
        let view = chat.view();
        let Row::Group { open: false, pictures, .. } = &view.rows[0] else {
            panic!("not a group: {:?}", view.rows);
        };
        let keys: Vec<_> = pictures.iter().map(|p| p.picture.clone()).collect();
        assert_eq!(keys, [Some("r1#0".to_string()), Some("t1#0".to_string()), None]);
        assert_eq!(chat.new_pictures(), [("t1#0".to_string(), "BBBB".to_string())]);
    }

    #[test]
    fn what_an_agent_tells_as_it_works_and_a_sub_agent_s_report_read_as_they_should() {
        let mut chat = Chat::new(1, "soul");
        let note = |id: &str, note, text: &str| Item::Note {
            id: id.into(),
            note,
            text: text.into(),
        };
        let tool = |id: &str, name: &str, detail: &str| Item::Tool {
            id: id.into(),
            name: name.into(),
            detail: detail.into(),
            status: Status::Done,
            pictures: vec![],
        };
        chat.apply(Ev::History {
            items: vec![
                note("n", NoteKind::Notice, "Hook: formatted 2 files"),
                note("r", NoteKind::Retrying, "2 5\noverloaded"),
                note("q", NoteKind::Retrying, "3 5"),
                note("c", NoteKind::Compacting, ""),
                // Not read: shown as nothing.
                note("x", NoteKind::Retrying, "soon"),
                tool("a", "agent_report", "Agent \"Count\" finished\n\n42 words"),
                tool("b", "agent_report", "Agent \"Lint\" finished"),
                tool("f", "web_fetch", "https://example.com/a"),
            ],
            more: false,
            reset: true,
        });
        let rows = chat.view().rows;
        let notes: Vec<String> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Note {
                    text, aside: false, ..
                } => Some(text.clone()),
                _ => None,
            })
            .collect();
        let mut tries = FluentArgs::new();
        tries.set("attempt", 2u32);
        tries.set("max", 5u32);
        tries.set("why", "overloaded");
        let mut alone = FluentArgs::new();
        alone.set("attempt", 3u32);
        alone.set("max", 5u32);
        assert_eq!(
            notes,
            [
                "Hook: formatted 2 files".to_string(),
                tr_args("chat-note-retrying", &tries),
                tr_args("chat-note-retrying-alone", &alone),
                tr("chat-note-compacting"),
            ]
        );
        // Each report stands on its own, named by the line it came as.
        let folds: Vec<(&str, &str, bool)> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Fold {
                    id,
                    label,
                    can_open,
                    ..
                } => Some((id.as_str(), label.as_str(), *can_open)),
                _ => None,
            })
            .collect();
        let mut url = FluentArgs::new();
        url.set("url", "https://example.com/a");
        let fetched = tr_args("chat-fetched", &url);
        assert_eq!(
            folds,
            [
                ("a", "Agent \"Count\" finished", true),
                ("b", "Agent \"Lint\" finished", false),
                ("f", fetched.as_str(), false),
            ]
        );
        chat.toggle("a");
        let view = chat.view();
        let opened = view.rows.iter().any(|row| {
            matches!(row, Row::Fold { id, body: Some(FoldBody::Output { text }), .. }
                if id == "a" && text == "42 words")
        });
        assert!(opened, "{:?}", view.rows);
    }

    #[test]
    fn a_note_of_several_lines_folds_under_its_first_and_opens_as_markdown() {
        let mut chat = Chat::new(1, "soul");
        let note = |id: &str, text: &str| Item::Note {
            id: id.into(),
            note: NoteKind::Notice,
            text: text.into(),
        };
        chat.apply(Ev::History {
            items: vec![
                note(
                    "d",
                    "Dreamer: ## Since this morning\n\n- The build passed.\n- **Two** notes merge.",
                ),
                note("h", "  Hook: formatted 2 files\n"),
                note("b", "**Heads up**\nThe disk is nearly full."),
            ],
            more: false,
            reset: true,
        });
        let rows = chat.view().rows;
        let shown: Vec<(&str, &str, &str)> = rows
            .iter()
            .filter_map(|row| match row {
                Row::Fold {
                    id, icon, label, ..
                } => Some((id.as_str(), *icon, label.as_str())),
                Row::Note { id, text, .. } => Some((id.as_str(), "across", text.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("d", "note", "Dreamer: Since this morning"),
                ("h", "across", "Hook: formatted 2 files"),
                ("b", "note", "Heads up"),
            ]
        );
        chat.toggle("d");
        let view = chat.view();
        let Some(Row::Fold {
            body: Some(FoldBody::Text { blocks: laid }),
            ..
        }) = view.rows.first()
        else {
            panic!("not open: {:?}", view.rows);
        };
        assert_eq!(laid, &blocks("- The build passed.\n- **Two** notes merge."));
        assert_eq!(note_label("Note:"), "Note:");
        assert_eq!(note_label("Two words: # kept"), "Two words: # kept");
    }

    #[test]
    fn a_file_shown_is_laid_out_once() {
        let mut chat = Chat::new(1, "codex");
        let text = "fn main() {\n    \"hi\"\n}\n";
        chat.apply(Ev::File {
            file: FileShown {
                path: "src/main.rs".into(),
                size: 2048,
                text: Some(text.into()),
                language: Some("rust".into()),
                spans: vec![(0, 2, "keyword".into()), (3, 7, "function".into()), (16, 20, "string".into())],
                ..FileShown::default()
            },
        });
        let file = chat.take_files().pop().expect("the file");
        assert!(chat.take_files().is_empty(), "given once");
        assert_eq!((file.name.as_str(), file.size.as_str(), file.kind), ("main.rs", "2 KB", "code"));
        let lines: Vec<Vec<(String, Option<String>)>> =
            file.lines.into_iter().map(|line| line.into_iter().map(|run| (run.t, run.k)).collect()).collect();
        let run = |t: &str, k: Option<&str>| (t.to_string(), k.map(str::to_string));
        assert_eq!(
            lines,
            [
                vec![run("fn", Some("keyword")), run(" ", None), run("main", Some("function")), run("() {", None)],
                vec![run("    ", None), run("\"hi\"", Some("string"))],
                vec![run("}", None)],
            ]
        );
        assert_eq!(file.note, None);

        // Markdown is laid out; a long one says only its start is shown.
        chat.apply(Ev::File {
            file: FileShown {
                path: "README.md".into(),
                size: 900_000,
                text: Some("# Title\n\nWords.".into()),
                cut: true,
                language: Some("markdown".into()),
                ..FileShown::default()
            },
        });
        let file = chat.take_files().pop().unwrap();
        assert_eq!(file.kind, "markdown");
        assert_eq!(file.blocks.len(), 2);
        assert!(file.note.is_some());

        // A picture as it is; one that could not be read, why not.
        chat.apply(Ev::File {
            file: FileShown {
                path: "/w/shot.png".into(),
                picture: Some("CCCC".into()),
                ..FileShown::default()
            },
        });
        let file = chat.take_files().pop().unwrap();
        assert_eq!((file.kind, file.picture.as_deref()), ("picture", Some("CCCC")));
        chat.apply(Ev::File {
            file: FileShown {
                path: "gone.txt".into(),
                error: Some("missing".into()),
                ..FileShown::default()
            },
        });
        let file = chat.take_files().pop().unwrap();
        assert_eq!((file.kind, file.note), ("none", Some(tr("chat-file-missing"))));

        // Spans that overlap or cut a character are let go, not trusted.
        let lines = code_lines("é = 1", &[(0, 1, "variable".into()), (0, 2, "keyword".into()), (5, 6, "number".into())]);
        assert_eq!(
            lines,
            [vec![
                CodeRun { t: "é".into(), k: Some("keyword".into()) },
                CodeRun { t: " = ".into(), k: None },
                CodeRun { t: "1".into(), k: Some("number".into()) },
            ]]
        );
        assert_eq!(size_words(830), "830 B");
        assert_eq!(size_words(3 << 20), "3.0 MB");
    }

    #[test]
    fn models_say_what_they_are_for() {
        let mut chat = Chat::new(1, "codex");
        chat.apply(Ev::Models {
            current: Some("gpt-5.5".into()),
            effort: None,
            models: vec![ModelChoice {
                id: "gpt-5.5".into(),
                name: "GPT-5.5".into(),
                efforts: Vec::new(),
                description: "Frontier model for coding".into(),
            }],
        });
        let model = chat.view().model.unwrap();
        assert_eq!(model.models[0].description, "Frontier model for coding");
    }

    fn task_agent(index: usize, phase: &str, status: &str, tokens: u64, started: i64, finished: Option<i64>) -> TaskAgent {
        TaskAgent {
            index,
            label: format!("review:{index}"),
            phase: Some(phase.into()),
            status: status.into(),
            tokens: Some(tokens),
            started_at_ms: Some(started),
            finished_at_ms: finished,
            ..TaskAgent::default()
        }
    }

    fn task_run(id: &str, status: &str, started: i64, agents: Vec<TaskAgent>) -> TaskRun {
        TaskRun {
            run_id: id.into(),
            name: format!("{id}-review"),
            description: "Review every change".into(),
            status: status.into(),
            phases: vec![
                crate::TaskPhase { title: "Review".into(), detail: None },
                crate::TaskPhase { title: "Verify".into(), detail: None },
                crate::TaskPhase { title: "Confirm".into(), detail: None },
            ],
            agents,
            started_at_ms: started,
            finished_at_ms: (status == "completed").then_some(started + 75 * 60_000),
            ..TaskRun::default()
        }
    }

    #[test]
    fn workflow_runs_group_by_whether_they_ended_and_their_agents_by_phase() {
        let mut chat = Chat::new(1, "soul");
        assert!(chat.tasks_line().is_none());
        let start = 1_764_000_000_000;
        let mut live = task_run("wf_live", "running", start, vec![
            task_agent(0, "Review", "completed", 192_000, start, Some(start + 1_123_000)),
            task_agent(1, "Review", "completed", 114_000, start, Some(start + 593_000)),
            task_agent(2, "Verify", "running", 71_000, start + 600_000, None),
            task_agent(3, "Verify", "waiting", 0, 0, None),
        ]);
        live.agents[0].result_preview = Some("Found 3 issues".into());
        let done = task_run("wf_done", "completed", start - 10_000_000, vec![
            task_agent(0, "Review", "completed", 2_100_000, start - 10_000_000, Some(start - 9_000_000)),
        ]);
        assert_eq!(chat.event_change(Ev::Tasks { runs: vec![done, live.clone()], reset: true }), ViewChange::Tasks);
        let line = chat.tasks_line().unwrap();
        assert_eq!(line.running, 1);
        assert!(line.label.contains('1'), "{}", line.label);
        assert_eq!(chat.view().tasks, Some(line.clone()));

        let view = chat.tasks_view_at(start + 780_000);
        assert!(view.live);
        assert_eq!(view.groups.iter().map(|g| g.id).collect::<Vec<_>>(), ["running", "finished"]);
        assert!(view.groups[0].open && !view.groups[1].open, "the ended ones fold while one runs");
        let run = &view.groups[0].runs[0];
        assert_eq!(run.id, "wf_live");
        assert_eq!(run.elapsed, duration_words(780));
        assert_eq!(run.tokens.as_deref().map(|t| t.contains("377k")), Some(true));
        assert_eq!(run.phases.len(), 3);
        let (review, verify, confirm) = (&run.phases[0], &run.phases[1], &run.phases[2]);
        assert_eq!((review.count.as_str(), verify.count.as_str(), confirm.count.as_str()), ("2/2", "0/2", "0/0"));
        assert_eq!(verify.cells, ["running", "waiting"]);
        assert!(review.open && !confirm.open);
        assert_eq!(review.agents[0].tokens, "192k");
        assert_eq!(review.agents[0].time, duration_words(1123));
        // A running agent's time goes on; a waiting one has none yet.
        assert_eq!(verify.agents[0].time, duration_words(180));
        assert_eq!(verify.agents[1].time, "");
        assert_eq!(verify.agents[1].tokens, "");
        // A row carries only what it shows; the agent's own page the rest.
        assert!(review.agents[0].result.is_none());
        let listed = serde_json::to_string(&view).unwrap();
        assert!(!listed.contains("Found 3 issues") && !listed.contains("stop_agent"), "{listed}");
        let page = |run: &str, index| chat.task_agent_page_at(run, index, start + 780_000);
        let working = page("wf_live", 2).unwrap();
        assert!(working.live);
        assert_eq!(working.agent.time, duration_words(180));
        let finished = page("wf_live", 0).unwrap();
        assert!(!finished.live);
        assert_eq!(finished.agent.result.as_deref(), Some("Found 3 issues"));
        assert!(page("wf_live", 9).is_none() && page("wf_gone", 0).is_none());
        let ended = &view.groups[1].runs[0];
        assert_eq!(ended.elapsed, duration_words(75 * 60));

        // A change replaces its run; the end of the last one running opens
        // what ended.
        let revision = line.revision;
        let mut over = live;
        over.status = "completed".into();
        over.finished_at_ms = Some(start + 900_000);
        for agent in &mut over.agents {
            agent.status = "completed".into();
        }
        chat.event_change(Ev::Tasks { runs: vec![over], reset: false });
        let line = chat.tasks_line().unwrap();
        assert!(line.revision > revision);
        assert_eq!(line.running, 0);
        let view = chat.tasks_view_at(start + 2_000_000);
        assert!(!view.live);
        assert_eq!(view.groups.len(), 1);
        assert!(view.groups[0].open);
        assert_eq!(view.groups[0].runs.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["wf_live", "wf_done"]);
        assert_eq!(view.groups[0].runs[0].elapsed, duration_words(900));

        // Agents filed under no phase still show; a reset to none clears all.
        let mut loose = task_run("wf_loose", "paused", start, vec![task_agent(0, "Elsewhere", "running", 5, start, None)]);
        loose.phases.clear();
        chat.event_change(Ev::Tasks { runs: vec![loose], reset: false });
        let view = chat.tasks_view_at(start + 1_000);
        let loose = &view.groups[0].runs[0];
        assert_eq!(loose.phases.len(), 1);
        assert_eq!(loose.phases[0].agents.len(), 1);
        // Paused, the line says so, with no spinner, and the sheet rests.
        let line = chat.tasks_line().unwrap();
        let mut args = FluentArgs::new();
        args.set("count", 1);
        assert_eq!((line.running, line.label), (0, tr_args("tasks-line-paused", &args)));
        assert!(!view.live);
        chat.event_change(Ev::Tasks { runs: vec![], reset: true });
        assert!(chat.tasks_line().is_none());
        assert!(chat.tasks_view_at(start).groups.is_empty());
    }

    #[test]
    fn the_dreamer_shows_on_the_tasks_line_and_first_in_the_sheet() {
        let mut chat = Chat::new(1, "soul");
        let start = 1_764_000_000_000;
        let now = start / 1000;
        let resting = Dreamer {
            model: "glm-5".into(),
            next_at: Some(now + 25 * 60),
            last: Some("quiet".into()),
            ..Dreamer::default()
        };
        let revision = chat.tasks_revision();
        assert_eq!(
            chat.event_change(Ev::Dreamer {
                dreamer: Some(resting.clone())
            }),
            ViewChange::Tasks
        );
        assert_ne!(chat.tasks_revision(), revision);
        let line = chat.tasks_line().unwrap();
        assert_eq!(
            (line.label.as_str(), line.running),
            ("Dreamer is resting", 0)
        );
        let view = chat.tasks_view_at(start);
        assert!(view.live, "its time to the next run counts down");
        assert_eq!(
            view.groups.iter().map(|g| g.id).collect::<Vec<_>>(),
            ["dreamer"]
        );
        let card = &view.groups[0].runs[0];
        assert_eq!(
            (card.name.as_str(), card.kind.as_str(), card.state.as_str()),
            ("Dreamer", "glm-5", "waiting")
        );
        let mut args = FluentArgs::new();
        args.set("time", duration_words(25 * 60));
        assert_eq!(card.state_label, tr_args("tasks-dreamer-next", &args));
        assert_eq!(card.agents, "Last run: nothing new");
        // The same again changes nothing.
        let revision = chat.tasks_revision();
        chat.event_change(Ev::Dreamer {
            dreamer: Some(resting.clone()),
        });
        assert_eq!(chat.tasks_revision(), revision);

        // Looking around, beside a workflow that ended: the line says so.
        let looking = Dreamer {
            running_since: Some(now - 90),
            next_at: None,
            ..resting.clone()
        };
        chat.event_change(Ev::Dreamer {
            dreamer: Some(looking),
        });
        chat.event_change(Ev::Tasks {
            runs: vec![task_run(
                "wf_done",
                "completed",
                start - 10_000_000,
                Vec::new(),
            )],
            reset: true,
        });
        let line = chat.tasks_line().unwrap();
        assert_eq!(
            (line.label.as_str(), line.running),
            ("Dreamer is looking around", 1)
        );
        let view = chat.tasks_view_at(start);
        assert_eq!(
            view.groups.iter().map(|g| g.id).collect::<Vec<_>>(),
            ["dreamer", "finished"]
        );
        let card = &view.groups[0].runs[0];
        assert_eq!(
            (card.state.as_str(), card.elapsed.clone()),
            ("running", duration_words(90))
        );
        // Beside a workflow at work: both are counted, in words too.
        chat.event_change(Ev::Tasks {
            runs: vec![task_run("wf_live", "running", start - 60_000, Vec::new())],
            reset: true,
        });
        let line = chat.tasks_line().unwrap();
        let mut args = FluentArgs::new();
        args.set("count", 2);
        assert_eq!(
            (line.label, line.running),
            (tr_args("tasks-line-running", &args), 2)
        );

        // Done for the day, its first run not had: as said; due already.
        let done = Dreamer {
            done_for_today: true,
            next_at: None,
            last: None,
            ..resting.clone()
        };
        chat.event_change(Ev::Dreamer {
            dreamer: Some(done),
        });
        let card = chat.tasks_view_at(start).groups.remove(0).runs.remove(0);
        assert_eq!(
            (card.state_label.as_str(), card.agents.as_str()),
            ("Done for today", "No run yet")
        );
        // A time no clock has, as a window may say it: soon, not a panic.
        let odd = Dreamer {
            next_at: Some(i64::MIN),
            ..resting.clone()
        };
        chat.event_change(Ev::Dreamer { dreamer: Some(odd) });
        let card = chat.tasks_view_at(start).groups.remove(0).runs.remove(0);
        assert_eq!(card.state_label, "Next run soon");
        let due = Dreamer {
            next_at: Some(now - 5),
            ..resting
        };
        chat.event_change(Ev::Dreamer { dreamer: Some(due) });
        let card = chat.tasks_view_at(start).groups.remove(0).runs.remove(0);
        assert_eq!(card.state_label, "Next run soon");

        // Gone: the line goes with the workflows.
        chat.event_change(Ev::Dreamer { dreamer: None });
        chat.event_change(Ev::Tasks {
            runs: vec![],
            reset: true,
        });
        assert!(chat.tasks_line().is_none());
    }

    #[test]
    fn a_change_is_merged_and_the_runs_kept_stay_within_the_cap() {
        let mut chat = Chat::new(1, "soul");
        let start = 1_764_000_000_000;
        let live = task_run("wf_live", "running", start - 1, vec![
            task_agent(0, "Review", "running", 1, start, None),
            task_agent(1, "Review", "running", 1, start, None),
        ]);
        let mut runs: Vec<TaskRun> = (0..crate::TASKS_KEPT + 5)
            .map(|at| task_run(&format!("wf_{at}"), "completed", start + at as i64, Vec::new()))
            .collect();
        runs.push(live.clone());
        chat.event_change(Ev::Tasks { runs, reset: true });
        // The oldest that ended went; the live one, older still, stayed.
        let view = chat.tasks_view_at(start + 1_000);
        assert_eq!(view.groups[0].runs[0].id, "wf_live");
        let kept: Vec<&str> = view.groups[1].runs.iter().map(|run| run.id.as_str()).collect();
        assert_eq!(kept.len(), crate::TASKS_KEPT - 1);
        assert!(!kept.contains(&"wf_5") && kept.contains(&"wf_6"), "{kept:?}");

        // Only what changed comes: one agent's count.
        let mut moved = live.clone();
        moved.agents[1].tokens = Some(64_000);
        let update = moved.changes_since(&live).unwrap();
        assert_eq!(update.agents.len(), 1);
        chat.event_change(Ev::Tasks { runs: vec![update], reset: false });
        let view = chat.tasks_view_at(start + 1_000);
        let run = &view.groups[0].runs[0];
        assert_eq!(run.description, live.description, "kept, as it did not change");
        assert_eq!(run.phases.len(), 3);
        let agents = &run.phases[0].agents;
        assert_eq!((agents[0].tokens.as_str(), agents[1].tokens.as_str()), ("1", "64k"));
    }
}
