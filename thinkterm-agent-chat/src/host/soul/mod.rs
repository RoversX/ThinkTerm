//! The phone joins the live Soul session registered for this mux and pane.
mod tools;

use super::{files, head, now, read_line, Out, Target};
use crate::soul_gateway::{mux_name, Endpoint, Gateway, Input, PaneState};
use crate::{
    AgentState, Ask, AskKind, Attachment, Choice, CommandInfo, ContextInfo, ContextPart, Dreamer,
    Ev, Item, ModelChoice, NoteKind, Op, PartKind, Question, QuestionOption, Status, TaskRun,
    Usage,
};
use anyhow::{bail, ensure, Context, Result};

use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::BufRead,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Deserialize)]
struct Operation {
    binding: String,
    request: Option<String>,
    #[serde(flatten)]
    op: Op,
}

pub(super) fn run(target: &Target, input: impl BufRead + Send + 'static, out: Out) -> Result<()> {
    let connection = (|| -> Result<_> {
        let endpoint = Endpoint::of(target)?;
        let gw = Gateway::connect(&endpoint)?;
        Ok((endpoint, gw, mux_name(target)?))
    })();
    let (endpoint, gw, mux) = match connection {
        Ok(connection) => connection,
        Err(err) => {
            out.error(Some(crate::Need::Unsupported), format!("Soul: {err:#}"))?;
            return Ok(());
        }
    };
    // A channel that breaks after attaching is redialled by the phone.
    bridge(target, input, &out, gw, mux, endpoint)
}

fn bridge(
    target: &Target,
    mut input: impl BufRead + Send + 'static,
    out: &Out,
    mut gw: Gateway,
    mux: String,
    endpoint: Endpoint,
) -> Result<()> {
    let tx = gw.tx.clone();
    std::thread::spawn(move || {
        while let Ok(Some(line)) = read_line(&mut input) {
            if tx.send(Input::Operation(line)).is_err() {
                return;
            }
        }
        let _ = tx.send(Input::Eof);
    });
    let mut chat: Option<Chat> = None;
    'attach: loop {
        let snapshot = gw.watch(&mux, Some(target.pane))?.pop();
        let binding = snapshot.as_ref().map(|p| p.binding.clone());
        if let Err(err) = refresh(&mut chat, snapshot, &mut gw, out, &endpoint) {
            if gw.watch(&mux, Some(target.pane))?.pop().map(|p| p.binding) != binding {
                continue;
            }
            return Err(err);
        }
        loop {
            let wait = if let Some(chat) = chat.as_mut() {
                chat.stream.flush(out)?;
                chat.due(&mut gw, out)?;
                chat.stream.wait().min(chat.until_due())
            } else {
                Duration::from_secs(30)
            };
            match gw.next(wait)? {
                Some(Input::Frame(frame)) if frame["event"] == "terminal.changed" => break,
                Some(Input::Frame(frame)) => {
                    if let Some(c) = chat.as_mut() {
                        let p = &frame["payload"];
                        if p["session_key"] == c.pane.session_key {
                            let result = match frame["event"].as_str() {
                                Some("chat") => c.stream_event(&mut gw, out, p),
                                Some("session.message") => c.history(&mut gw, out, Page::Refresh),
                                Some("workflow.event") => c.task_changed(out, &p["run"]),
                                Some("terminal.notice") => c.notice(out, p),
                                _ => Ok(()),
                            };
                            if let Err(err) = result {
                                if gw.watch(&mux, Some(target.pane))?.pop().map(|p| p.binding)
                                    != binding
                                {
                                    continue 'attach;
                                }
                                return Err(err);
                            }
                        }
                    }
                }
                Some(Input::Operation(line)) => {
                    let op: Operation = match serde_json::from_str(&line) {
                        Ok(op) => op,
                        // An app from before Soul chat sends a sound op with
                        // no binding: say what to do, not what serde missed.
                        Err(_) if serde_json::from_str::<Op>(&line).is_ok() => {
                            out.refused("Soul chat needs the latest ThinkTerm app on this device")?;
                            continue;
                        }
                        Err(error) => {
                            out.refused(error.to_string())?;
                            continue;
                        }
                    };
                    let result = (|| {
                        let c = chat.as_mut().context("Soul session is unavailable")?;
                        ensure!(op.binding == c.identity(), "Soul conversation changed");
                        if let Op::Send { text, attachments, .. } = op.op {
                            return c.submit(&mut gw, out, text, attachments);
                        }
                        c.operate(&mut gw, out, op.op)?;
                        Ok(true)
                    })();
                    if let Some(request) = op.request {
                        out.send(&Ev::Submission {
                            request,
                            accepted: matches!(result, Ok(true)),
                        })?;
                    }
                    if let Err(error) = result {
                        out.refused(format!("{error:#}"))?;
                    }
                }
                Some(Input::Disconnected(err)) => bail!("{err}"),
                Some(Input::Eof) => return Ok(()),
                None => {}
            }
        }
    }
}

fn refresh(
    chat: &mut Option<Chat>,
    snapshot: Option<PaneState>,
    gw: &mut Gateway,
    out: &Out,
    endpoint: &Endpoint,
) -> Result<()> {
    match snapshot {
        Some(pane) => {
            let same = chat.as_ref().is_some_and(|c| {
                c.pane.binding == pane.binding && c.pane.session_key == pane.session_key
            });
            if same {
                let chat = chat.as_mut().expect("matching live binding");
                let previous = std::mem::replace(&mut chat.pane, pane);
                let (was, now_running) =
                    (previous.active_run.clone(), chat.pane.active_run.clone());
                if let Some(ended) = was
                    .as_deref()
                    .filter(|run| now_running.as_deref() != Some(*run))
                {
                    // A run ended, another perhaps started at once.
                    if chat.stream.run == ended {
                        chat.clear_stream(out)?;
                    }
                    chat.history(gw, out, Page::Refresh)?;
                    chat.run_over(gw, out, ended)?;
                }
                if let Some(started) = now_running
                    .as_deref()
                    .filter(|run| was.as_deref() != Some(*run))
                {
                    chat.run_started(gw, out, started)?;
                }
                {
                    for ask in previous.asks.iter().filter_map(ask_of) {
                        if !chat
                            .pane
                            .asks
                            .iter()
                            .filter_map(ask_of)
                            .any(|a| a.id == ask.id)
                        {
                            out.send(&Ev::Resolved { id: ask.id })?;
                        }
                    }
                }
                chat.state(out)?;
            } else {
                let mut next = Chat::new(pane, endpoint.clone());
                out.send(&Ev::Binding {
                    id: next.identity(),
                    session_key: Some(next.pane.session_key.clone()),
                })?;
                let info = next.call(gw, "sessions.get", json!({}))?;
                next.title = next.title_of(&info);
                out.send(&Ev::Hello {
                    agent: "soul".into(),
                    protocol: crate::PROTOCOL,
                    guessed: false,
                    title: next.title.clone(),
                })?;
                next.locate(gw);
                next.history(gw, out, Page::Initial)?;
                if let Some(run) = next.pane.active_run.clone() {
                    next.joined_run(run, out)?;
                }
                if let (Some(run), Some(snapshot)) =
                    (&next.pane.active_run, next.pane.stream.take())
                {
                    next.stream = Stream {
                        run: run.clone(),
                        seq: snapshot.seq,
                        text_dirty: !snapshot.text.is_empty(),
                        reasoning_dirty: !snapshot.reasoning.is_empty(),
                        text: snapshot.text,
                        reasoning: snapshot.reasoning,
                        ..Default::default()
                    };
                    next.stream.flush(out)?;
                }
                next.state(out)?;
                let menu = next.action(gw, json!({"kind":"models"}))?;
                next.action_result(menu, out)?;
                next.context(gw, out, &info)?;
                next.tasks_listed(out)?;
                *chat = Some(next);
            }
        }
        None => {
            *chat = None;
            out.send(&Ev::Binding {
                id: String::new(),
                session_key: None,
            })?;
            out.error(
                Some(crate::Need::Unsupported),
                "Soul has no live conversation bound to this pane",
            )?;
        }
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Initial,
    Older,
    Refresh,
}

#[derive(Default)]
struct Stream {
    run: String,
    seq: u64,
    text: String,
    reasoning: String,
    text_dirty: bool,
    reasoning_dirty: bool,
    sent: Option<Instant>,
    /// Which piece of the reply, and of its reasoning, is being written: a
    /// tool called, or a note said, after some of either starts the next,
    /// so that what was said and what was done show in the order they
    /// came.
    piece: usize,
    /// The tools' items, taken back as the stream ends: the run's records
    /// stand for them then.
    tools: Vec<String>,
    /// Calls started and not done yet: the tool, what it was asked where
    /// said (its digest: a file written may be large), and its item.
    pending: VecDeque<(String, Option<u64>, String)>,
    /// How many notices were said, for their ids. They go as the stream
    /// ends, as all of it: what Soul keeps a record of comes back with the
    /// run's records, where it was said.
    notices: usize,
    /// A note that stands only until what it waits on comes: the model's
    /// service tried again, earlier turns being summed up.
    passing: Option<String>,
}

/// What a call was asked, told apart from what another call was asked
/// without keeping it.
fn digest(args: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    args.hash(&mut hasher);
    hasher.finish()
}

/// The id of piece `piece` of a run's reply or reasoning (`what`).
fn piece_id(run: &str, what: &str, piece: usize) -> String {
    match piece {
        0 => format!("{run}-{what}"),
        n => format!("{run}-{what}-{n}"),
    }
}

/// The longest notice kept, and the most calls kept waiting on their
/// other half: started and not done, or asked and not answered.
const NOTICE_KEPT: usize = 2000;
const CALLS_KEPT: usize = 64;
/// The longest record kept that something other than the person put in the
/// conversation: a report the Dreamer sends the Live Agent, whole.
const NOTE_KEPT: usize = 32 << 10;

impl Stream {
    /// Every item the stream made, which the run's records stand for once
    /// it ends.
    fn made(self) -> Vec<String> {
        if self.run.is_empty() {
            return Vec::new();
        }
        let mut ids = self.tools;
        for piece in 0..=self.piece {
            ids.push(piece_id(&self.run, "reply", piece));
            ids.push(piece_id(&self.run, "reason", piece));
        }
        ids.extend(self.passing);
        ids.extend((1..=self.notices).map(|notice| format!("{}-notice-{notice}", self.run)));
        ids
    }

    fn wait(&self) -> Duration {
        if !self.text_dirty && !self.reasoning_dirty {
            return Duration::from_secs(30);
        }
        self.sent.map_or(Duration::ZERO, |at| {
            Duration::from_millis(150).saturating_sub(at.elapsed())
        })
    }

    fn flush(&mut self, out: &Out) -> Result<()> {
        if !self.wait().is_zero() {
            return Ok(());
        }
        if std::mem::take(&mut self.reasoning_dirty) {
            out.send(&Ev::partial(Item::Thinking {
                id: piece_id(&self.run, "reason", self.piece),
                text: self.reasoning.clone(),
            }))?;
        }
        if std::mem::take(&mut self.text_dirty) {
            out.send(&Ev::partial(Item::Text {
                id: piece_id(&self.run, "reply", self.piece),
                text: self.text.clone(),
            }))?;
        }
        self.sent = Some(Instant::now());
        Ok(())
    }

    /// Something other than words comes: what was written of this piece
    /// goes whole, and words after it start the next.
    fn next_piece(&mut self, out: &Out) -> Result<()> {
        if self.text.is_empty() && self.reasoning.is_empty() {
            return Ok(());
        }
        if !self.reasoning.is_empty() {
            out.send(&Ev::item(Item::Thinking {
                id: piece_id(&self.run, "reason", self.piece),
                text: std::mem::take(&mut self.reasoning),
            }))?;
        }
        if !self.text.is_empty() {
            out.send(&Ev::item(Item::Text {
                id: piece_id(&self.run, "reply", self.piece),
                text: std::mem::take(&mut self.text),
            }))?;
        }
        self.text_dirty = false;
        self.reasoning_dirty = false;
        self.piece += 1;
        Ok(())
    }

    /// A tool call started, or done (`done`): its item, made as it
    /// started, or now. Soul names no call: one done is the one started
    /// with the same tool and arguments, else the same tool.
    fn tool(&mut self, out: &Out, p: &Value, done: bool, cwd: Option<&str>) -> Result<()> {
        let Some(name) = p["tool_name"].as_str() else {
            return Ok(());
        };
        self.passed(out)?;
        self.next_piece(out)?;
        let args = p["tool_args"].as_str();
        let digest = args.map(digest);
        let started = if done {
            self.pending
                .iter()
                .position(|(tool, asked, _)| tool == name && *asked == digest)
                .or_else(|| self.pending.iter().position(|(tool, _, _)| tool == name))
                .and_then(|at| self.pending.remove(at))
                .map(|(_, _, id)| id)
        } else if digest.is_some() {
            // Soul says a call starts twice: as the model writes it, with
            // no arguments yet, and as it runs, with them. The second is
            // the first one's row, told in full.
            self.pending
                .iter_mut()
                .find(|(tool, asked, _)| tool == name && asked.is_none())
                .map(|(_, asked, id)| {
                    *asked = digest;
                    id.clone()
                })
        } else {
            None
        };
        let id = started.unwrap_or_else(|| {
            let id = format!("{}-tool-{}", self.run, self.tools.len());
            self.tools.push(id.clone());
            if !done {
                self.pending
                    .push_back((name.to_owned(), digest, id.clone()));
                if self.pending.len() > CALLS_KEPT {
                    self.pending.pop_front();
                }
            }
            id
        });
        let finished = done.then(|| tools::Done {
            output: p["tool_output"].as_str().unwrap_or_default(),
            is_error: p["is_error"] == true,
            refused: p["extra"]["permission_review"]["approved"] == false,
        });
        out.send(&Ev::item(tools::tool_item(id, name, args, finished, cwd)))?;
        Ok(())
    }

    /// What Soul tells as it works, said where it comes.
    fn notice(&mut self, out: &Out, text: &str) -> Result<()> {
        let text = head(text.trim(), NOTICE_KEPT);
        if text.is_empty() {
            return Ok(());
        }
        self.next_piece(out)?;
        self.notices += 1;
        out.send(&Ev::item(Item::Note {
            id: format!("{}-notice-{}", self.run, self.notices),
            note: NoteKind::Notice,
            text,
        }))?;
        Ok(())
    }

    /// A note that stands until what it waits on comes (`what` in its id),
    /// in place of one before it.
    fn pass(&mut self, out: &Out, note: NoteKind, what: &str, text: String) -> Result<()> {
        self.next_piece(out)?;
        let id = format!("{}-{what}", self.run);
        if let Some(before) = self.passing.take().filter(|before| *before != id) {
            out.send(&Ev::RemoveItems { ids: vec![before] })?;
        }
        out.send(&Ev::item(Item::Note {
            id: id.clone(),
            note,
            text,
        }))?;
        self.passing = Some(id);
        Ok(())
    }

    /// What the note that stands waited on came.
    fn passed(&mut self, out: &Out) -> Result<()> {
        if let Some(id) = self.passing.take() {
            out.send(&Ev::RemoveItems { ids: vec![id] })?;
        }
        Ok(())
    }

    /// What the stream of its run says, past its start and end: words,
    /// tool calls, notes. `cwd` is where Soul works.
    fn event(&mut self, out: &Out, p: &Value, cwd: Option<&str>) -> Result<()> {
        let extra = &p["extra"];
        match extra["kind"].as_str().unwrap_or_default() {
            kind @ ("tool_call_started" | "tool_call_completed") => {
                self.tool(out, p, kind == "tool_call_completed", cwd)?;
            }
            // Said as Soul's own screen says it.
            "tool_loop_alert" => self.notice(
                out,
                &format!(
                    "Tool loop guard {}: {}",
                    extra["level"].as_str().unwrap_or("warning"),
                    string(extra, "message")
                ),
            )?,
            "hook_notice" => self.notice(out, &format!("Hook: {}", string(extra, "message")))?,
            "notice" => self.notice(out, &string(extra, "message"))?,
            "background_review" => self.notice(out, &string(extra, "summary"))?,
            "compact_failed" => {
                self.passed(out)?;
                self.notice(out, &string(extra, "message"))?;
            }
            // What a compaction writes on its way is its summary, not the
            // reply: it shows once done, as a record.
            "compacting" | "compact_started" | "compact_delta" => {
                if self.passing != Some(format!("{}-compacting", self.run)) {
                    self.pass(out, NoteKind::Compacting, "compacting", String::new())?;
                }
            }
            "retrying" => {
                let error = string(extra, "error");
                let why = error.lines().map(str::trim).find(|line| !line.is_empty());
                let text = format!(
                    "{} {}\n{}",
                    extra["attempt"].as_u64().unwrap_or(1),
                    extra["max_attempts"].as_u64().unwrap_or(1),
                    head(why.unwrap_or_default(), 300)
                );
                self.pass(out, NoteKind::Retrying, "retry", text)?;
            }
            kind => {
                if let Some(text) = p["text"].as_str() {
                    self.passed(out)?;
                    if kind == "steered" {
                        self.text.clear();
                    }
                    append(&mut self.text, text);
                    self.text_dirty = true;
                }
                if let Some(text) = p["reasoning"].as_str() {
                    self.passed(out)?;
                    if extra["is_delta"] != true {
                        self.reasoning.clear();
                    }
                    append(&mut self.reasoning, text);
                    self.reasoning_dirty = true;
                }
            }
        }
        Ok(())
    }
}

struct Chat {
    pane: PaneState,
    older: Option<u64>,
    total: u64,
    replies: u64,
    stream: Stream,
    /// Where Soul's gateway is, for what a terminal's connection may not
    /// ask (the usage ledger).
    endpoint: Endpoint,
    /// The conversation's own name, as last said.
    title: Option<String>,
    /// The state last said, and since when (unix seconds).
    shown: Option<(AgentState, u64)>,
    /// The run under way, as this bridge saw it start.
    run: Option<Run>,
    /// The newest of the person's records read: its index and time.
    newest_said: Option<(u64, u64)>,
    /// The last run whose end was taken in: its stream and the terminal
    /// both tell of it.
    over: Option<String>,
    /// How fast the model wrote in a run, as its stream's end said it
    /// (output tokens a second): the run's id and the speed.
    speed: Option<(String, u32)>,
    /// How long the last run that ended worked, as said: its id, what it
    /// was said after, and the seconds. The speed may come after it, and
    /// it is said again with it.
    worked: Option<(String, String, u64)>,
    /// A connection of its own for what one watching a terminal may not
    /// ask for (the usage ledger, the workflow runs): opened once, kept.
    side: Option<Gateway>,
    /// The workflow runs as sent, and the changes held back meanwhile.
    tasks: Tasks,
    /// When to read the conversation's name again: Soul writes it a while
    /// after the first answer, with a model call of its own.
    title_due: Option<Instant>,
    /// Where the Soul in the pane works: paths are shown from there.
    cwd: Option<String>,
    /// Tool calls and results read apart.
    calls: Calls,
    /// The list a command last offered to pick from, as the phone was
    /// asked it: the ask's id, and the list.
    pick: Option<(String, Pick)>,
}

/// A list a command of Soul's offers to pick one from where there is no
/// list to browse (`{"pick": {question, header, command, options:
/// [{label, description, value}]}}`): the phone is asked it as a question,
/// and the one picked runs `command value` -- `/resume` with a session's key.
#[derive(Debug, PartialEq)]
struct Pick {
    question: String,
    header: String,
    command: String,
    /// The options as the phone shows them, each label once, and what
    /// the command runs with for each.
    options: Vec<(QuestionOption, String)>,
}

impl Pick {
    /// The list Soul sent; none when it is none, or no command of its own
    /// runs with what is picked.
    fn of(v: &Value) -> Option<Pick> {
        let command = v["command"].as_str()?;
        if !command.starts_with('/') || command.len() < 2 || command.contains(char::is_whitespace) {
            return None;
        }
        let mut options: Vec<(QuestionOption, String)> = Vec::new();
        for o in v["options"].as_array()? {
            let value = o["value"]
                .as_str()
                .filter(|value| !value.trim().is_empty() && !value.contains(['\n', '\r']))?;
            let named = string(o, "label");
            let named = match named.trim() {
                "" => value.to_owned(),
                label => label.to_owned(),
            };
            // An answer names its option by its label: two sessions of one
            // name are told apart.
            let mut label = named.clone();
            let mut n = 1;
            while options.iter().any(|(option, _)| option.label == label) {
                n += 1;
                label = format!("{named} ({n})");
            }
            let option = QuestionOption {
                label,
                description: string(o, "description"),
            };
            options.push((option, value.to_owned()));
        }
        (!options.is_empty()).then(|| Pick {
            question: string(v, "question"),
            header: string(v, "header"),
            command: command.to_owned(),
            options,
        })
    }

    fn ask(&self, id: String) -> Ask {
        Ask {
            id,
            kind: AskKind::Question,
            network_access: false,
            cancel_turn: false,
            body: String::new(),
            reason: None,
            cwd: None,
            choices: vec![Choice::Accept, Choice::Decline],
            questions: vec![Question {
                question: self.question.clone(),
                header: self.header.clone(),
                options: self
                    .options
                    .iter()
                    .map(|(option, _)| option.clone())
                    .collect(),
                multi: false,
            }],
        }
    }

    /// What the phone's answer runs: the command, with what goes with the
    /// option picked.
    fn command(&self, answers: &[String], selections: &[Vec<String>]) -> Result<String> {
        let label = match (selections, answers) {
            ([picked], _) if picked.len() == 1 => &picked[0],
            ([], [answer]) => answer,
            _ => bail!("pick one"),
        };
        let (_, value) = self
            .options
            .iter()
            .find(|(option, _)| &option.label == label)
            .context("that is none of the options")?;
        Ok(format!("{} {value}", self.command))
    }
}

/// What is kept to show a tool's result with what its call asked when the
/// two are read apart: the call on a page older than its result, or a
/// result read after its call.
#[derive(Default)]
struct Calls {
    /// Calls read whose results were not read with them, by call id, with
    /// their arguments: a result read later shows what its call asked.
    asked: VecDeque<(String, String)>,
    /// Results read before their calls, by call id: shown again with what
    /// was asked once the call is read.
    unasked: VecDeque<(String, Value)>,
}

/// A run of Soul's, from when it started to when it ends: how long its turn
/// worked is said after the last thing that came of it.
struct Run {
    id: String,
    /// When it started (unix seconds).
    since: u64,
    /// Records from this index on came of it.
    from: u64,
    /// The last item that came of it.
    last: Option<String>,
}

/// How far back the start of a run the chat joins under way is looked for.
const JOINED_RUN_AT_MOST: Duration = Duration::from_secs(30 * 60);

/// How long the phone waits after a turn to read the conversation's name
/// again.
const TITLE_AGAIN: Duration = Duration::from_secs(10);

/// How often a workflow run's changes are sent at most: a run of many
/// agents changes many times a second as their tokens are counted.
const TASKS_EVERY: Duration = Duration::from_secs(1);
/// The longest description, result or error of a run, or of one of its
/// agents, sent: what a phone's sheet has room for.
const TASK_TEXT: usize = 2000;
const TASK_NAME: usize = 200;

/// Most snapshots fit in one write. Split oversized batches on run
/// boundaries first, and an individual large run into mergeable updates.
fn send_tasks(out: &Out, runs: Vec<TaskRun>, reset: bool, budget: usize) -> Result<()> {
    let event = Ev::Tasks { runs, reset };
    let line = serde_json::to_string(&event)?;
    if line.len() <= budget {
        return Ok(out.raw(&line)?);
    }
    drop(line);
    let Ev::Tasks { mut runs, .. } = event else { unreachable!() };
    let tail = if runs.len() > 1 {
        runs.split_off(runs.len() / 2)
    } else {
        let run = runs.first_mut().context("empty task event exceeds line budget")?;
        // All scalar fields accompany each continuation. Move the lists
        // out before cloning so the header costs the same for any run.
        let mut agents = std::mem::take(&mut run.agents);
        let mut phases = std::mem::take(&mut run.phases);
        let mut next = run.clone();
        next.partial = true;
        next.description.clear();
        if agents.len() > 1 {
            next.agents = agents.split_off(agents.len() / 2);
        } else if phases.len() > 1 {
            next.phases = phases.split_off(phases.len() / 2);
            next.append_phases = true;
        } else {
            bail!("one workflow entry exceeds the chat line budget");
        }
        run.agents = agents;
        run.phases = phases;
        vec![next]
    };
    send_tasks(out, runs, reset, budget)?;
    send_tasks(out, tail, false, budget)
}

/// The workflow runs as sent: when each was last, and its changes since
/// that wait their turn ([`TASKS_EVERY`]).
#[derive(Default)]
struct Tasks {
    sent: HashMap<String, Instant>,
    held: HashMap<String, TaskRun>,
    /// Each live run as the client has it, which the next change of it is
    /// told against ([`TaskRun::changes_since`]). One that ended is let
    /// go: it changes no more.
    shown: HashMap<String, TaskRun>,
}

impl Tasks {
    /// What to send of `run` now: the whole of it the first time, then
    /// what changed since; none when nothing did.
    fn told(&mut self, run: TaskRun) -> Option<TaskRun> {
        let update = match self.shown.get(&run.run_id) {
            Some(before) => run.changes_since(before)?,
            None => run.clone(),
        };
        if run.is_final() {
            self.shown.remove(&run.run_id);
        } else {
            self.shown.insert(run.run_id.clone(), run);
        }
        Some(update)
    }

    /// When the next change held back is due.
    fn next_due(&self) -> Option<Instant> {
        self.held
            .keys()
            .filter_map(|id| self.sent.get(id))
            .map(|at| *at + TASKS_EVERY)
            .min()
    }
}

/// A run as Soul's gateway tells it (`WorkflowRunSnapshot`), as a phone is
/// sent it: without what it does not show (the agents' prompts, the run's
/// log and script), its words cut to what a sheet has room for.
fn task_of(run: &Value) -> Option<TaskRun> {
    let mut run = match TaskRun::deserialize(run) {
        Ok(run) => run,
        Err(err) => {
            log::debug!("agent chat: a Soul workflow run not read: {err}");
            return None;
        }
    };
    let cut = |text: &mut String, max: usize| {
        if text.len() > max {
            let mut end = max;
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            text.truncate(end);
            text.push('…');
        }
    };
    cut(&mut run.name, TASK_NAME);
    cut(&mut run.description, TASK_TEXT);
    for text in [&mut run.result_preview, &mut run.error]
        .into_iter()
        .flatten()
    {
        cut(text, TASK_TEXT);
    }
    for phase in &mut run.phases {
        cut(&mut phase.title, TASK_NAME);
        if let Some(detail) = &mut phase.detail {
            cut(detail, TASK_NAME);
        }
    }
    for agent in &mut run.agents {
        cut(&mut agent.label, TASK_NAME);
        for text in [&mut agent.phase, &mut agent.model].into_iter().flatten() {
            cut(text, TASK_NAME);
        }
        for text in [&mut agent.result_preview, &mut agent.error]
            .into_iter()
            .flatten()
        {
            cut(text, TASK_TEXT);
        }
    }
    Some(run)
}

/// When a record was kept, in unix seconds: Soul keeps most in seconds and
/// some in milliseconds. None for one without a believable time.
fn kept_at(record: &Value) -> Option<u64> {
    let time = record["timestamp"].as_u64()?;
    let secs = if time > 100_000_000_000 {
        time / 1000
    } else {
        time
    };
    (secs > 1_000_000_000).then_some(secs)
}

impl Chat {
    /// The chat with the window `pane`, before anything is read or said.
    fn new(pane: PaneState, endpoint: Endpoint) -> Chat {
        Chat {
            pane,
            older: None,
            total: 0,
            replies: 0,
            stream: Stream::default(),
            endpoint,
            title: None,
            shown: None,
            run: None,
            newest_said: None,
            over: None,
            speed: None,
            worked: None,
            side: None,
            tasks: Tasks::default(),
            title_due: None,
            cwd: None,
            calls: Calls::default(),
            pick: None,
        }
    }

    fn identity(&self) -> String {
        format!("{}:{}", self.pane.binding, self.pane.session_key)
    }

    fn call(&self, gateway: &mut Gateway, method: &str, mut params: Value) -> Result<Value> {
        params["session_key"] = json!(self.pane.session_key);
        params["binding"] = json!(self.pane.binding);
        gateway.call(method, params)
    }

    fn action(&self, gw: &mut Gateway, action: Value) -> Result<Value> {
        self.call(gw, "terminal.action", json!({"action":action}))
    }

    fn state(&mut self, out: &Out) -> Result<()> {
        let state = self.pane.state();
        let since = match (state, &self.run) {
            // Working counts from the run's start, a question asked on the
            // way included.
            (AgentState::Working, Some(run)) => run.since,
            _ => match self.shown {
                Some((shown, at)) if shown == state => at,
                _ => now(),
            },
        };
        self.shown = Some((state, since));
        out.send(&Ev::State {
            state,
            since: Some(since),
        })?;
        for ask in self.pane.asks.iter().filter_map(ask_of) {
            out.send(&Ev::Ask { ask })?;
        }
        // A list still to pick from, as the window's asks are: a history
        // read anew takes every ask off the phone.
        if let Some((id, pick)) = &self.pick {
            out.send(&Ev::Ask {
                ask: pick.ask(id.clone()),
            })?;
        }
        Ok(())
    }

    /// A run this bridge saw start. Soul keeps the person's words as it
    /// starts but tells of new records only once it ends: they are read
    /// now, so what was sent shows as taken. Nothing more hangs on that
    /// read, so a failed one is let go.
    fn run_started(&mut self, gw: &mut Gateway, out: &Out, run: &str) -> Result<()> {
        if self.run.as_ref().is_some_and(|r| r.id == run) {
            return Ok(());
        }
        self.run = Some(Run {
            id: run.to_owned(),
            since: now(),
            from: self.total,
            last: None,
        });
        if let Err(err) = self.history(gw, out, Page::Refresh) {
            log::debug!("agent chat: Soul records not read as a run started: {err:#}");
        }
        Ok(())
    }

    /// A run already under way when the chat opened: taken to have started
    /// with the newest of the person's records, Soul's own notes kept among
    /// them being as new -- unless that is older than [`JOINED_RUN_AT_MOST`],
    /// when the run may well have been started by something else (a
    /// scheduled job), and it is taken to have started now. Soul does not
    /// say when a run began.
    fn joined_run(&mut self, run: String, out: &Out) -> Result<()> {
        let (from, since) = self
            .newest_said
            .filter(|(_, at)| now().saturating_sub(*at) < JOINED_RUN_AT_MOST.as_secs())
            .unwrap_or((self.total, now()));
        self.run = Some(Run {
            id: run,
            since,
            from,
            last: None,
        });
        self.shown = None;
        self.state(out)
    }

    fn action_result(&mut self, value: Value, out: &Out) -> Result<()> {
        if value["unconfirmed"] == true {
            out.send(&Ev::Unconfirmed)?;
            return Ok(());
        }
        if let Some(models) = value.get("models") {
            out.send(&Ev::Models {
                current: value["current"].as_str().map(String::from),
                effort: value["effort"].as_str().map(String::from),
                models: serde_json::from_value::<Vec<ModelChoice>>(models.clone())?,
            })?;
            out.send(&Ev::Commands {
                commands: serde_json::from_value::<Vec<CommandInfo>>(value["commands"].clone())?,
            })?;
        }
        // In the Live Agent's window, how its Dreamer goes; a menu without
        // one says there is none (any more: it may have gone while no phone
        // watched).
        match value.get("dreamer") {
            Some(dreamer) => self.dreamer(out, dreamer)?,
            None if value.get("models").is_some() => self.dreamer(out, &Value::Null)?,
            None => {}
        }
        if let Some(pick) = value.get("pick").and_then(Pick::of) {
            // The list, to pick from rather than read (`text` says it for
            // a phone that cannot). One at a time: an older one goes.
            self.replies += 1;
            let ask = pick.ask(format!("pick-{}", self.replies));
            if let Some((older, _)) = self.pick.replace((ask.id.clone(), pick)) {
                out.send(&Ev::Resolved { id: older })?;
            }
            return Ok(out.send(&Ev::Ask { ask })?);
        }
        if let Some(text) = value["text"].as_str() {
            self.reply(out, text)?;
        }
        Ok(())
    }

    /// Whether `ask` is a list offered to pick from that another took the
    /// place of: none of the window's own asks.
    fn picked_before(&self, ask: &str) -> bool {
        ask.starts_with("pick-")
            && self.pick.as_ref().map_or(true, |(id, _)| id != ask)
            && !self
                .pane
                .asks
                .iter()
                .any(|p| p["id"] == ask || p["batch_id"] == ask)
    }

    /// Words for the phone that are no record of the conversation: what a
    /// command says, or the window has for this chat.
    fn reply(&mut self, out: &Out, text: &str) -> Result<()> {
        self.replies += 1;
        Ok(out.send(&Ev::item(Item::Text {
            id: format!("action-{}", self.replies),
            text: text.to_owned(),
        }))?)
    }

    /// What the window has for this chat apart from its conversation
    /// (`terminal.notice`): the answer to a `/btw` asked from here, or how
    /// the Live Agent's Dreamer goes.
    fn notice(&mut self, out: &Out, p: &Value) -> Result<()> {
        if let Some(dreamer) = p.get("dreamer") {
            self.dreamer(out, dreamer)?;
        }
        match p["text"].as_str().map(str::trim) {
            Some(text) if !text.is_empty() => self.reply(out, &head(text, NOTE_KEPT)),
            _ => Ok(()),
        }
    }

    /// How the Dreamer goes, as the window said it: none for null, or for
    /// what does not read as one (logged for debugging: Soul sends whole
    /// unix seconds, and anything else is a change on its side).
    fn dreamer(&mut self, out: &Out, dreamer: &Value) -> Result<()> {
        let read = Dreamer::deserialize(dreamer);
        if let (Err(err), false) = (&read, dreamer.is_null()) {
            log::debug!("agent chat: Soul's Dreamer state not read: {err}");
        }
        let dreamer = read.ok().map(|mut dreamer| {
            dreamer.model = head(&dreamer.model, TASK_NAME);
            if let Some(last) = &mut dreamer.last {
                *last = head(last, TASK_NAME);
            }
            dreamer
        });
        Ok(out.send(&Ev::Dreamer { dreamer })?)
    }

    fn history(&mut self, gw: &mut Gateway, out: &Out, page: Page) -> Result<()> {
        if page == Page::Older && self.older.is_none() {
            return Ok(());
        }
        let before = if page == Page::Older {
            self.older
        } else {
            None
        };
        let listed = self.call(
            gw,
            "sessions.messages.list",
            json!({"limit":20, "before_index":before}),
        )?;
        let messages = listed["messages"]
            .as_array()
            .context("invalid Soul history")?;
        let total = listed["total"]
            .as_u64()
            .context("missing Soul history size")?;
        let start = messages
            .first()
            .and_then(|v| v["index"].as_u64())
            .unwrap_or(total);
        let older = page == Page::Older;
        // Only new records are added to what the phone has, keeping the
        // older pages it opened; else the page is all it has after them.
        let append = page == Page::Refresh && start <= self.total && self.total <= total;
        let total_before = self.total;
        let read: Vec<&Value> = messages
            .iter()
            .filter(|v| !append || v["index"].as_u64().is_some_and(|i| i >= total_before))
            .collect();
        if !older && !append {
            // What the phone had goes, and with it what was kept to show
            // its tools' results.
            self.calls = Calls::default();
        }
        let asked = calls_in(&read);
        // When each item came about, said after the items; the newest of the
        // person's records; and the last item of the run under way.
        let mut times = Vec::new();
        let mut items = Vec::new();
        for message in &read {
            let made = self.calls.items(message, &asked, self.cwd.as_deref());
            let secs = kept_at(message);
            if let Some(secs) = secs {
                times.extend(made.iter().map(|item| (item.id().to_owned(), secs)));
            }
            let index = message["index"].as_u64().unwrap_or_default();
            if !older {
                if message["type"] == "user" {
                    if let Some(secs) = secs {
                        self.newest_said = Some((index, secs));
                    }
                } else if let (Some(run), Some(item)) = (self.run.as_mut(), made.last()) {
                    if index >= run.from {
                        run.last = Some(item.id().to_owned());
                    }
                }
            }
            items.extend(made);
        }
        if append {
            for item in items {
                out.send(&Ev::item(item))?;
            }
        } else {
            self.older = (listed["has_more"] == true).then_some(start);
            out.send(&Ev::History {
                items,
                more: self.older.is_some(),
                reset: !older,
            })?;
            if !older {
                self.state(out)?;
            }
        }
        if older {
            // Results shown before their calls were read: with what the
            // calls asked now.
            for item in self.calls.answered_before(&asked, self.cwd.as_deref()) {
                out.send(&Ev::item(item))?;
            }
        } else {
            self.calls.keep_asked(&read, &asked);
        }
        if !times.is_empty() {
            out.send(&Ev::Times { times })?;
        }
        if page != Page::Older {
            self.total = total;
        }
        Ok(())
    }

    fn clear_stream(&mut self, out: &Out) -> Result<()> {
        let ids = std::mem::take(&mut self.stream).made();
        if !ids.is_empty() {
            out.send(&Ev::RemoveItems { ids })?;
        }
        Ok(())
    }

    /// A run ended: how long it worked, said after the last thing that came
    /// of it; the name the conversation may have been given since; how full
    /// the context is now. Taken in once a run, as both its stream and the
    /// terminal tell of the end -- and only for the run this pane had: one
    /// queued behind it ends unstarted when it is stopped.
    fn run_over(&mut self, gw: &mut Gateway, out: &Out, run: &str) -> Result<()> {
        if self.over.as_deref() == Some(run) || !self.run.as_ref().is_some_and(|r| r.id == run) {
            return Ok(());
        }
        self.over = Some(run.to_owned());
        if let Some(Run {
            since,
            last: Some(after),
            ..
        }) = self.run.take()
        {
            let seconds = now().saturating_sub(since);
            out.send(&Ev::Worked {
                id: format!("{run}-worked"),
                after: after.clone(),
                seconds,
                speed: self.speed_of(run),
            })?;
            self.worked = Some((run.to_owned(), after, seconds));
        }
        self.title_due = Some(Instant::now() + TITLE_AGAIN);
        self.session_changed(gw, out)
    }

    /// How fast the model wrote in `run`, where its stream's end said so.
    fn speed_of(&self, run: &str) -> Option<u32> {
        self.speed
            .as_ref()
            .filter(|(of, _)| of == run)
            .map(|&(_, speed)| speed)
    }

    /// The stream's end said how fast the model wrote in `run` (Soul's own
    /// figure: the provider's where it gives one, else timed from the
    /// first output to the last). Should its end have been said already,
    /// as the terminal can tell of it first, it is said again with it.
    fn speed_told(&mut self, out: &Out, run: &str, speed: u32) -> Result<()> {
        self.speed = Some((run.to_owned(), speed));
        if let Some((of, after, seconds)) = &self.worked {
            if of == run {
                out.send(&Ev::Worked {
                    id: format!("{run}-worked"),
                    after: after.clone(),
                    seconds: *seconds,
                    speed: Some(speed),
                })?;
            }
        }
        Ok(())
    }

    /// How long until something is due: the conversation's name read
    /// again, a workflow run's change held back sent.
    fn until_due(&self) -> Duration {
        [self.title_due, self.tasks.next_due()]
            .into_iter()
            .flatten()
            .min()
            .map_or(Duration::from_secs(30), |at| {
                at.saturating_duration_since(Instant::now())
            })
    }

    fn due(&mut self, gw: &mut Gateway, out: &Out) -> Result<()> {
        if self.title_due.is_some_and(|at| at <= Instant::now()) {
            self.title_due = None;
            self.session_changed(gw, out)?;
        }
        if self.tasks.next_due().is_some_and(|at| at <= Instant::now()) {
            let now = Instant::now();
            let sent = &self.tasks.sent;
            let due: Vec<String> = self
                .tasks
                .held
                .keys()
                .filter(|id| sent.get(*id).is_none_or(|at| *at + TASKS_EVERY <= now))
                .cloned()
                .collect();
            let mut runs = Vec::new();
            for id in due {
                let update = self.tasks.held.remove(&id).and_then(|run| self.tasks.told(run));
                if let Some(update) = update {
                    self.tasks.sent.insert(id, now);
                    runs.push(update);
                }
            }
            if !runs.is_empty() {
                send_tasks(out, runs, false, crate::CHAT_LINE_BYTES)?;
            }
        }
        Ok(())
    }

    /// The session's live runs and recent history when the chat opens.
    /// When Soul does not tell them, the chat is told of none: a client
    /// opening it again keeps the runs it showed before, and one of them
    /// may have ended unseen meanwhile, to be shown running for good.
    fn tasks_listed(&mut self, out: &Out) -> Result<()> {
        let key = self.pane.session_key.clone();
        let listed = match self.side("workflows.list", json!({"session_key": key})) {
            Ok(listed) => listed,
            Err(err) => {
                log::debug!("agent chat: Soul workflow runs not read: {err:#}");
                self.tasks = Tasks::default();
                return send_tasks(out, Vec::new(), true, crate::CHAT_LINE_BYTES);
            }
        };
        let mut runs: Vec<TaskRun> = listed
            .as_array()
            .map(|runs| runs.iter().filter_map(task_of).collect())
            .unwrap_or_default();
        crate::retain_recent_tasks(&mut runs);
        let now = Instant::now();
        let mut tasks = Tasks::default();
        for run in &runs {
            tasks.sent.insert(run.run_id.clone(), now);
            if !run.is_final() {
                tasks.shown.insert(run.run_id.clone(), run.clone());
            }
        }
        send_tasks(out, runs, true, crate::CHAT_LINE_BYTES)?;
        self.tasks = tasks;
        Ok(())
    }

    /// A workflow run changed (`workflow.event`): sent now, unless one of
    /// its changes went out less than [`TASKS_EVERY`] ago -- then held,
    /// the latest only, until its turn. Its end goes at once. What is sent
    /// is what changed ([`Tasks::told`]), and nothing when nothing did.
    fn task_changed(&mut self, out: &Out, run: &Value) -> Result<()> {
        let Some(run) = task_of(run) else {
            return Ok(());
        };
        let id = run.run_id.clone();
        let now = Instant::now();
        let turn = self
            .tasks
            .sent
            .get(&id)
            .is_none_or(|at| *at + TASKS_EVERY <= now);
        if turn || run.is_final() {
            self.tasks.held.remove(&id);
            if let Some(update) = self.tasks.told(run) {
                self.tasks.sent.insert(id, now);
                send_tasks(out, vec![update], false, crate::CHAT_LINE_BYTES)?;
            }
        } else {
            self.tasks.held.insert(id, run);
        }
        Ok(())
    }

    /// Where the Soul in the pane works now, as far as it says: kept as it
    /// was when it does not.
    fn locate(&mut self, gw: &mut Gateway) {
        match self.action(gw, json!({"kind":"working_directory"})) {
            Ok(location) => {
                // Whole, on this machine, where Soul runs: C:\work too.
                if let Some(cwd) = location["cwd"]
                    .as_str()
                    .filter(|cwd| std::path::Path::new(cwd).is_absolute())
                {
                    self.cwd = Some(cwd.to_owned());
                }
            }
            Err(err) => log::debug!("agent chat: Soul's working directory not read: {err:#}"),
        }
    }

    /// What Soul says of the session now: its name, sent when it changed,
    /// and the context for its model. What cannot be read is left out, not
    /// the chat.
    fn session_changed(&mut self, gw: &mut Gateway, out: &Out) -> Result<()> {
        let info = match self.call(gw, "sessions.get", json!({})) {
            Ok(info) => info,
            Err(err) => {
                log::debug!("agent chat: Soul session not read: {err:#}");
                return Ok(());
            }
        };
        let title = self.title_of(&info);
        if title != self.title {
            self.title = title.clone();
            out.send(&Ev::Title { title })?;
        }
        self.locate(gw);
        self.context(gw, out, &info)
    }

    /// The conversation's own name in what `sessions.get` says: none where
    /// Soul has only its key for it.
    fn title_of(&self, info: &Value) -> Option<String> {
        info["title"]
            .as_str()
            .map(str::trim)
            .filter(|title| !title.is_empty() && *title != self.pane.session_key)
            .map(String::from)
    }

    /// How full the context is and what fills it, with the session's tokens
    /// so far, worked out as the Soul in the pane does: where it runs, and
    /// with the model it talks to (`info`, from `sessions.get`).
    fn context(&mut self, gw: &mut Gateway, out: &Out, info: &Value) -> Result<()> {
        let mut params = json!({});
        if let Some(cwd) = &self.cwd {
            params["cwd"] = json!(cwd);
        }
        if let Some(provider) = info["provider_id"].as_str() {
            params["provider_override"] = json!(provider);
        }
        if let Some(model) = info["model_id"].as_str() {
            params["model_override"] = json!(model);
        }
        let snapshot = match self.call(gw, "sessions.context", params) {
            Ok(result) => result["snapshot"].clone(),
            Err(err) => {
                log::debug!("agent chat: Soul context not read: {err:#}");
                return Ok(());
            }
        };
        let totals = self.totals().unwrap_or_else(|err| {
            log::debug!("agent chat: Soul usage not read: {err:#}");
            Usage::default()
        });
        out.send(&Ev::Context {
            context: context_of(&snapshot, totals),
        })?;
        Ok(())
    }

    /// `method` asked on the connection of the bridge's own, for what one
    /// watching a terminal may not ask: dialled the first time, and again
    /// after one that failed.
    fn side(&mut self, method: &str, params: Value) -> Result<Value> {
        if self.side.is_none() {
            self.side = Some(Gateway::connect(&self.endpoint)?);
        }
        let gw = self.side.as_mut().expect("side connection");
        let answer = match gw.call(method, params) {
            Ok(answer) => answer,
            Err(err) => {
                self.side = None;
                return Err(err);
            }
        };
        // Nothing else is asked of this connection: let what it was told go.
        while let Ok(Some(_)) = gw.next(Duration::ZERO) {}
        Ok(answer)
    }

    /// The session's tokens so far, from Soul's usage ledger. The ledger
    /// holds what the gateway has seen since it started. Soul counts cached
    /// input within input; the phone shows the two apart.
    fn totals(&mut self) -> Result<Usage> {
        let key = self.pane.session_key.clone();
        let ledger = self.side("usage.ledger", json!({"session_key": key}))?;
        let entries = ledger["entries"]
            .as_array()
            .context("invalid Soul usage ledger")?;
        let sum = |key: &str| entries.iter().filter_map(|e| e[key].as_u64()).sum::<u64>();
        let some = |n: u64| (n > 0).then_some(n);
        let cached = sum("cached_input_tokens");
        Ok(Usage {
            input: some(sum("input_tokens").saturating_sub(cached)),
            output: some(sum("output_tokens")),
            cache_read: some(cached),
            reasoning: some(sum("reasoning_tokens")),
            // Taken out of input just above.
            cache_in_input: Some(false),
            ..Default::default()
        })
    }

    fn stream_event(&mut self, gw: &mut Gateway, out: &Out, p: &Value) -> Result<()> {
        let Some(run) = p["run_id"].as_str() else {
            return Ok(());
        };
        let terminal = matches!(p["state"].as_str(), Some("Final" | "Aborted" | "Error"));
        let ours = self.pane.active_run.as_deref() == Some(run)
            || self.stream.run == run
            || self.run.as_ref().is_some_and(|r| r.id == run);
        // Only this pane's run: one queued behind it that a stop ended
        // unstarted must not take the stream it has.
        if !ours || (!terminal && self.pane.active_run.as_deref() != Some(run)) {
            return Ok(());
        }
        if self.stream.run != run {
            self.clear_stream(out)?;
            self.stream = Stream {
                run: run.into(),
                ..Default::default()
            };
            if !terminal {
                // Its first words, should the terminal not have told of its
                // start yet.
                self.run_started(gw, out, run)?;
            }
        }
        if terminal {
            let speed = p["usage"]["output_tokens_per_second"]
                .as_u64()
                .and_then(|speed| u32::try_from(speed).ok())
                .filter(|&speed| speed > 0);
            if let Some(speed) = speed {
                self.speed_told(out, run, speed)?;
            }
            self.clear_stream(out)?;
            self.history(gw, out, Page::Refresh)?;
            self.run_over(gw, out, run)?;
            if p["state"] == "Error" {
                out.send(&Ev::item(Item::Note {
                    id: format!("{run}-error"),
                    note: NoteKind::Failed,
                    text: string(p, "text"),
                }))?;
            }
            return Ok(());
        }
        let seq = p["seq"].as_u64().context("missing Soul stream sequence")?;
        if seq <= self.stream.seq {
            return Ok(());
        }
        self.stream.seq = seq;
        self.stream.event(out, p, self.cwd.as_deref())
    }

    fn submit(
        &mut self,
        gw: &mut Gateway,
        out: &Out,
        text: String,
        attachments: Vec<Attachment>,
    ) -> Result<bool> {
        let (prompt, images) = attached_prompt(&text, &attachments)?;
        let result = self.action(
            gw,
            json!({"kind":"say","text":prompt,"display":text,"images":images}),
        )?;
        let confirmed = result["unconfirmed"] != true;
        self.action_result(result, out)?;
        Ok(confirmed)
    }

    fn operate(&mut self, gw: &mut Gateway, out: &Out, op: Op) -> Result<()> {
        match op {
            Op::Older => self.history(gw, out, Page::Older)?,
            Op::Interrupt => {
                let run = self
                    .pane
                    .active_run
                    .as_ref()
                    .context("Soul has no active turn")?;
                self.call(gw, "sessions.abort", json!({"run_id":run}))?;
            }
            // One of a list a command offered: it runs that command.
            Op::Answer {
                ask,
                choice,
                answers,
                selections,
            } if self.pick.as_ref().is_some_and(|(id, _)| *id == ask) => {
                let (id, pick) = self.pick.take().expect("a pick");
                let command = match choice {
                    Choice::Decline => None,
                    Choice::Accept | Choice::AcceptForSession => {
                        match pick.command(&answers, &selections) {
                            Ok(command) => Some(command),
                            Err(err) => {
                                self.pick = Some((id, pick));
                                return Err(err);
                            }
                        }
                    }
                };
                out.send(&Ev::Resolved { id })?;
                if let Some(command) = command {
                    self.submit(gw, out, command, vec![])?;
                }
            }
            // A list another took the place of, still on a phone that missed
            // that: it goes.
            Op::Answer { ask, .. } if self.picked_before(&ask) => {
                out.send(&Ev::Resolved { id: ask })?;
            }
            Op::Answer {
                ask,
                choice,
                answers,
                selections,
            } => {
                let p = self
                    .pane
                    .asks
                    .iter()
                    .find(|p| p["id"] == ask || p["batch_id"] == ask)
                    .context("request is no longer pending")?;
                if let Some(qs) = p["questions"].as_array() {
                    let cancelled = choice == Choice::Decline;
                    let replies = if cancelled {
                        Vec::new()
                    } else {
                        question_replies(qs, answers, selections)?
                    };
                    self.call(
                        gw,
                        "question.resolve",
                        json!({"batch_id":ask,"cancelled":cancelled,"answers":replies}),
                    )?;
                } else {
                    let decision = match choice {
                        Choice::Accept => "Allow",
                        Choice::Decline => "Deny",
                        Choice::AcceptForSession => {
                            ensure!(p["allow_session"] == true, "a session grant is unavailable");
                            "AllowAlways"
                        }
                    };
                    self.call(
                        gw,
                        "exec.approval.resolve",
                        json!({"id":ask,"decision":decision}),
                    )?;
                }
            }
            Op::SetModel { model, effort, .. } => {
                let result =
                    self.action(gw, json!({"kind":"model","model":model,"effort":effort}))?;
                self.action_result(result, out)?;
                // Another model may have another window.
                self.session_changed(gw, out)?;
            }
            Op::Send { .. } => unreachable!("handled at submission"),
            // Only the terminal connection validates the pane binding. The gateway
            // supports workflow mutations only on its unrestricted connection.
            Op::Task { .. } => bail!(crate::WORKFLOW_CONTROLS_UNAVAILABLE),
            Op::PickCodex { .. } => bail!("no Codex conversation to choose"),
            Op::Open { path } => {
                let location = self.action(gw, json!({"kind":"working_directory"}))?;
                let cwd = PathBuf::from(
                    location["cwd"]
                        .as_str()
                        .context("Soul could not confirm its working directory")?,
                );
                ensure!(
                    cwd.is_absolute(),
                    "Soul returned a relative working directory"
                );
                // A big picture takes a while to read and scale: off the
                // loop, so the reply keeps streaming meanwhile.
                let out = out.clone();
                std::thread::spawn(move || {
                    let file = files::open(&path, Some(cwd.as_path()));
                    if let Err(err) = out.send(&Ev::File { file }) {
                        log::debug!("agent chat: a file shown went nowhere: {err}");
                    }
                });
            }
            Op::Install | Op::Reload => bail!("Soul uses its native gateway"),
        }
        Ok(())
    }
}

/// Earlier clients joined an ordered selection into one string. Only accept a
/// unique decoding when the option labels themselves can contain the separator.
fn legacy_selections(answer: &str, options: &[Value]) -> Result<Vec<String>> {
    use std::collections::HashMap;
    let mut paths = HashMap::from([(0, Some(Vec::<String>::new()))]);
    for label in options
        .iter()
        .filter_map(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        for (at, picks) in paths.clone() {
            let start = if at == 0 {
                0
            } else if answer[at..].starts_with(", ") {
                at + 2
            } else {
                continue;
            };
            if !answer[start..].starts_with(label) {
                continue;
            }
            paths
                .entry(start + label.len())
                .and_modify(|path| *path = None)
                .or_insert_with(|| {
                    picks.map(|mut p| {
                        p.push(label.to_owned());
                        p
                    })
                });
        }
    }
    paths
        .remove(&answer.len())
        .flatten()
        .filter(|p| !p.is_empty())
        .context("ambiguous or unknown selection; send the individual options")
}

fn question_replies(
    qs: &[Value],
    answers: Vec<String>,
    selections: Vec<Vec<String>>,
) -> Result<Vec<Value>> {
    let picks = if selections.is_empty() {
        ensure!(answers.len() == qs.len(), "answer each question");
        let mut picks = Vec::new();
        for (q, answer) in qs.iter().zip(answers) {
            let labels = q["options"]
                .as_array()
                .context("missing question options")?;
            let selected = if q["multi_select"] == true {
                legacy_selections(&answer, labels)?
            } else {
                vec![answer]
            };
            picks.push(selected);
        }
        picks
    } else {
        selections
    };
    ensure!(picks.len() == qs.len(), "answer each question");
    qs.iter()
        .zip(picks)
        .map(|(q, selected)| {
            let options = q["options"]
                .as_array()
                .context("missing question options")?;
            ensure!(
                !selected.is_empty()
                    && (q["multi_select"] == true || selected.len() == 1)
                    && selected
                        .iter()
                        .all(|label| options.iter().any(|o| o.as_str() == Some(label))),
                "invalid question selection"
            );
            Ok(json!({"id": q["id"], "selected": selected}))
        })
        .collect()
}

fn string(v: &Value, k: &str) -> String {
    v[k].as_str().unwrap_or_default().to_owned()
}

impl Calls {
    /// A record as items. A tool's result shows with what its call asked,
    /// where the call was read: with it (`calls`), or before it. A result
    /// read before its call (that is on an older page) shows what came of
    /// it alone, until the call is read.
    fn items(
        &mut self,
        record: &Value,
        calls: &HashMap<String, String>,
        cwd: Option<&str>,
    ) -> Vec<Item> {
        match record["type"].as_str() {
            Some("tool_result") => {
                let call = string(record, "call_id");
                let asked = calls.get(&call).cloned().or_else(|| {
                    let at = self.asked.iter().position(|(id, _)| *id == call)?;
                    self.asked.remove(at).map(|(_, args)| args)
                });
                if asked.is_none() && !call.is_empty() {
                    self.unasked.push_back((call, record.clone()));
                    if self.unasked.len() > CALLS_KEPT {
                        self.unasked.pop_front();
                    }
                }
                result_item(record, asked.as_deref(), cwd)
                    .into_iter()
                    .collect()
            }
            Some("virtual_tool_result") => result_item(record, record["args"].as_str(), cwd)
                .into_iter()
                .collect(),
            _ => history_items(record),
        }
    }

    /// The calls among `read` whose results were not read with them: a
    /// later read may bring them.
    fn keep_asked(&mut self, read: &[&Value], calls: &HashMap<String, String>) {
        let answered: HashSet<&str> = read
            .iter()
            .filter(|record| record["type"] == "tool_result")
            .filter_map(|record| record["call_id"].as_str())
            .collect();
        for (id, args) in calls {
            if answered.contains(id.as_str()) || self.asked.iter().any(|(held, _)| held == id) {
                continue;
            }
            self.asked.push_back((id.clone(), args.clone()));
            if self.asked.len() > CALLS_KEPT {
                self.asked.pop_front();
            }
        }
    }

    /// Results read before their calls, which `calls` (an older page) has:
    /// their items again, with what was asked.
    fn answered_before(&mut self, calls: &HashMap<String, String>, cwd: Option<&str>) -> Vec<Item> {
        let mut items = Vec::new();
        self.unasked.retain(|(id, record)| match calls.get(id) {
            Some(args) => {
                items.extend(result_item(record, Some(args), cwd));
                false
            }
            None => true,
        });
        items
    }
}

/// The calls `records` ask for, by id: what each was asked (the JSON text
/// of its arguments).
fn calls_in(records: &[&Value]) -> HashMap<String, String> {
    records
        .iter()
        .filter(|record| record["type"] == "assistant")
        .flat_map(|record| record["tool_calls"].as_array().into_iter().flatten())
        .filter_map(|call| {
            let id = call["call_id"].as_str().filter(|id| !id.is_empty())?;
            Some((id.to_owned(), string(call, "arguments")))
        })
        .collect()
}

/// A tool's result as an item, with what its call asked where known.
fn result_item(record: &Value, args: Option<&str>, cwd: Option<&str>) -> Option<Item> {
    let index = record["index"].as_u64()?;
    Some(tools::tool_item(
        format!("msg-{index}"),
        record["name"].as_str().unwrap_or_default(),
        args,
        Some(tools::Done {
            output: record["output"].as_str().unwrap_or_default(),
            is_error: record["is_error"] == true,
            refused: false,
        }),
        cwd,
    ))
}

/// A record as items, other than a tool's result.
fn history_items(v: &Value) -> Vec<Item> {
    let Some(i) = v["index"].as_u64() else {
        return vec![];
    };
    let id = format!("msg-{i}");
    match v["type"].as_str() {
        // What the person did not write: as Soul's own screen shows it.
        Some("user") if v.get("shown").is_some() => match v["shown"].as_str() {
            // For the model alone.
            Some("hidden") => vec![],
            // A sub-agent's report: the line it came as, over the report.
            Some("report") => {
                let report = &v["report"];
                let line = report["line"].as_str().unwrap_or_default().trim();
                let text = report["text"].as_str().unwrap_or_default().trim();
                let detail = match (line.is_empty(), text.is_empty()) {
                    (false, false) => format!("{line}\n\n{text}"),
                    (false, true) => line.to_owned(),
                    _ => text.to_owned(),
                };
                vec![Item::Tool {
                    id,
                    name: "agent_report".into(),
                    detail,
                    status: if report["failed"] == true {
                        Status::Failed
                    } else {
                        Status::Done
                    },
                    pictures: vec![],
                }]
            }
            _ => {
                let text = v["display_text"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .or(v["text"].as_str())
                    .unwrap_or_default();
                let text = head(text.trim(), NOTE_KEPT);
                if text.is_empty() {
                    return vec![];
                }
                vec![Item::Note {
                    id,
                    note: NoteKind::Notice,
                    text,
                }]
            }
        },
        Some("user") => vec![Item::User {
            id,
            text: head(
                v["display_text"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or(v["text"].as_str())
                    .unwrap_or(""),
                128 << 10,
            ),
            attachments: (0..v["image_count"].as_u64().unwrap_or(0).min(64))
                .map(|i| Attachment {
                    name: format!("Image {}", i + 1),
                    image: true,
                    ..Default::default()
                })
                .collect(),
        }],
        Some("assistant") => {
            let mut items = Vec::new();
            if let Some(t) = v["reasoning"].as_str().filter(|s| !s.is_empty()) {
                items.push(Item::Thinking {
                    id: format!("{id}-reason"),
                    text: head(t, 32 << 10),
                });
            }
            if let Some(t) = v["text"].as_str().filter(|s| !s.is_empty()) {
                items.push(Item::Text {
                    id,
                    text: head(t, 128 << 10),
                });
            }
            items
        }
        Some("compact_summary") => vec![Item::Note {
            id,
            note: NoteKind::Compacted,
            text: head(v["summary"].as_str().unwrap_or(""), 32 << 10),
        }],
        _ => vec![],
    }
}

/// What `sessions.context` says of the context, as the phone shows it.
fn context_of(snapshot: &Value, totals: Usage) -> ContextInfo {
    let tokens = |key: &str| snapshot[key].as_u64().filter(|n| *n > 0);
    let window = tokens("context_window_tokens");
    let mut parts: Vec<ContextPart> = Vec::new();
    for category in snapshot["categories"].as_array().into_iter().flatten() {
        let Some(n) = category["display_tokens"]
            .as_u64()
            .or(category["estimated_tokens"].as_u64())
            .filter(|n| *n > 0)
        else {
            continue;
        };
        let kind = match category["id"].as_str() {
            Some("system_prompt") => PartKind::System,
            Some("system_tools") => PartKind::Tools,
            Some("instruction_files" | "skills" | "memory") => PartKind::Instructions,
            Some("messages") => PartKind::Messages,
            _ => PartKind::Other,
        };
        match parts.iter_mut().find(|part| part.kind == kind) {
            Some(part) => part.tokens += n,
            None => parts.push(ContextPart { kind, tokens: n }),
        }
    }
    ContextInfo {
        // The model's own count of the last request, where it gave one.
        used: tokens("provider_input_tokens").or(tokens("display_input_tokens")),
        window,
        parts,
        // Soul says how much is left before it compacts, which shrinks with
        // the fill, not where that is: none rather than a moving mark.
        compacts_at: None,
        totals,
        limits: Vec::new(),
    }
}

fn append(out: &mut String, delta: &str) {
    let mut n = (256usize << 10).saturating_sub(out.len()).min(delta.len());
    while !delta.is_char_boundary(n) {
        n -= 1;
    }
    out.push_str(&delta[..n]);
}

fn ask_of(v: &Value) -> Option<Ask> {
    if let Some(id) = v["batch_id"].as_str() {
        let questions = v["questions"]
            .as_array()?
            .iter()
            .map(|q| Question {
                question: string(q, "question"),
                header: string(q, "header"),
                multi: q["multi_select"] == true,
                options: q["options"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|o| {
                        let label = o.as_str()?;
                        let detail = q["option_details"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .find(|d| d["label"] == label);
                        Some(QuestionOption {
                            label: label.into(),
                            description: detail
                                .map(|d| string(d, "description"))
                                .unwrap_or_default(),
                        })
                    })
                    .collect(),
            })
            .collect();
        return Some(Ask {
            id: id.into(),
            kind: AskKind::Question,
            network_access: false,
            cancel_turn: false,
            body: String::new(),
            reason: None,
            cwd: None,
            choices: vec![Choice::Accept, Choice::Decline],
            questions,
        });
    }
    let id = v["id"].as_str()?;
    let mut body = format!("{}\n{}", string(v, "action"), string(v, "command_display"));
    for field in ["preview", "risk_reason"] {
        if let Some(line) = v[field].as_str() {
            body.push('\n');
            body.push_str(line);
        }
    }
    if v["sandbox_bypass_requested"] == true {
        body.push_str("\nRun outside the sandbox");
    }
    for field in ["resources", "additional_permissions"] {
        for value in v[field].as_array().into_iter().flatten() {
            body.push('\n');
            body.push_str(&value.to_string());
        }
    }
    let mut choices = vec![Choice::Accept, Choice::Decline];
    if v["allow_session"] == true {
        choices.insert(1, Choice::AcceptForSession);
    }
    Some(Ask {
        id: id.into(),
        kind: AskKind::Command,
        network_access: false,
        cancel_turn: false,
        body,
        reason: v["tool_name"].as_str().map(String::from),
        cwd: None,
        choices,
        questions: vec![],
    })
}

fn attached_prompt(text: &str, attachments: &[Attachment]) -> Result<(String, Vec<Value>)> {
    use base64::Engine;
    use std::io::Read;
    let mut prompt = text.to_owned();
    let mut images = Vec::new();
    let mut budget = 12usize << 20;
    for a in attachments {
        let path = Path::new(a.path.as_deref().context("attachment has no path")?);
        if !a.image {
            prompt.push('\n');
            prompt.push_str(&path.to_string_lossy());
            continue;
        }
        let mut bytes = Vec::new();
        let file = std::fs::File::open(path)?;
        ensure!(file.metadata()?.is_file(), "image must be a regular file");
        file.take(budget as u64 + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= budget, "images exceed the Soul input limit");
        budget -= bytes.len();
        let format = image::guess_format(&bytes)?;
        let (width, height) = image::ImageReader::with_format(std::io::Cursor::new(&bytes), format)
            .into_dimensions()?;
        let mime = format.to_mime_type();
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        images.push(json!({"mime_type":mime,"width":width,"height":height,"data_url":format!("data:{mime};base64,{data}")}));
    }
    Ok((prompt, images))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What was sent to the phone, event by event.
    fn sent(file: &mut std::fs::File) -> Vec<Ev> {
        use std::io::{Read, Seek};
        file.rewind().unwrap();
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        file.set_len(0).unwrap();
        file.rewind().unwrap();
        text.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn a_run_s_words_tools_and_notes_show_in_the_order_they_came() {
        let mut file = tempfile::tempfile().unwrap();
        let out = Out::new(Box::new(file.try_clone().unwrap()));
        let mut stream = Stream {
            run: "r".into(),
            ..Default::default()
        };
        let ls = r#"{"cmd":"ls"}"#;
        let read = r#"{"path":"/w/a.rs"}"#;
        for p in [
            json!({"text": "Let me look."}),
            // Started as the model writes the call, then as it runs.
            json!({"extra": {"kind": "tool_call_started"}, "tool_name": "read_file", "tool_args": null}),
            json!({"extra": {"kind": "tool_call_started"}, "tool_name": "read_file", "tool_args": read}),
            json!({"extra": {"kind": "tool_call_started"}, "tool_name": "exec_command", "tool_args": ls}),
            // Done in another order than started.
            json!({"extra": {"kind": "tool_call_completed", "permission_review": null},
                "tool_name": "exec_command", "tool_args": ls,
                "tool_output": "Process exited with code 0\nOutput:\na.rs", "is_error": false}),
            json!({"extra": {"kind": "tool_call_completed"}, "tool_name": "read_file", "tool_args": read,
                "tool_output": "fn a() {}", "is_error": false}),
            // An alert names a tool: it is no call.
            json!({"extra": {"kind": "tool_loop_alert", "level": "warning", "message": "same call 3 times"},
                "tool_name": "exec_command"}),
            json!({"extra": {"kind": "retrying", "attempt": 2, "max_attempts": 5, "delay_ms": 1000,
                "error": "overloaded\nrequest 42"}}),
            json!({"extra": {"kind": "retrying", "attempt": 3, "max_attempts": 5, "delay_ms": 2000,
                "error": "overloaded"}}),
            json!({"extra": {"kind": "compacting"}}),
            json!({"extra": {"kind": "compact_delta"}, "text": "Summary of the work"}),
            json!({"text": "Done."}),
        ] {
            stream.event(&out, &p, Some("/w")).unwrap();
        }
        stream.flush(&out).unwrap();
        let command = |status, output: &str, exit| Item::Command {
            id: "r-tool-1".into(),
            command: "ls".into(),
            status,
            output: output.into(),
            exit,
            looks: vec![],
            pictures: vec![],
        };
        let read_item = |status| Item::Command {
            id: "r-tool-0".into(),
            command: "read a.rs".into(),
            status,
            output: String::new(),
            exit: None,
            looks: vec![crate::Look {
                kind: crate::LookKind::Read,
                target: "a.rs".into(),
                path: Some("/w/a.rs".into()),
            }],
            pictures: vec![],
        };
        let note = |id: &str, note, text: &str| {
            Ev::item(Item::Note {
                id: id.into(),
                note,
                text: text.into(),
            })
        };
        let gone = |id: &str| Ev::RemoveItems {
            ids: vec![id.into()],
        };
        assert_eq!(
            sent(&mut file),
            [
                Ev::item(Item::Text {
                    id: "r-reply".into(),
                    text: "Let me look.".into(),
                }),
                Ev::item(tools::tool_item(
                    "r-tool-0".into(),
                    "read_file",
                    None,
                    None,
                    Some("/w")
                )),
                Ev::item(read_item(Status::Running)),
                Ev::item(command(Status::Running, "", None)),
                Ev::item(command(Status::Done, "a.rs", Some(0))),
                Ev::item(read_item(Status::Done)),
                note(
                    "r-notice-1",
                    NoteKind::Notice,
                    "Tool loop guard warning: same call 3 times"
                ),
                note("r-retry", NoteKind::Retrying, "2 5\noverloaded"),
                note("r-retry", NoteKind::Retrying, "3 5\noverloaded"),
                gone("r-retry"),
                note("r-compacting", NoteKind::Compacting, ""),
                // The words that come take the note's place, and the
                // summary was none of them.
                gone("r-compacting"),
                Ev::partial(Item::Text {
                    id: "r-reply-1".into(),
                    text: "Done.".into(),
                }),
            ]
        );
        // As it ends, all it made goes.
        assert!(stream.passing.is_none() && stream.pending.is_empty());
        let mut made = stream.made();
        made.sort();
        assert_eq!(
            made,
            [
                "r-notice-1",
                "r-reason",
                "r-reason-1",
                "r-reply",
                "r-reply-1",
                "r-tool-0",
                "r-tool-1"
            ]
        );
    }

    #[test]
    fn a_list_to_pick_from_is_asked_and_the_one_picked_runs_the_command() {
        let sent = json!({
            "question": "Which session to resume?",
            "header": "Resume",
            "command": "/resume",
            "options": [
                {"label": "Fix the build", "description": "app · 2h ago", "value": "tui:one"},
                {"label": "Fix the build", "description": "web · 1d ago", "value": "tui:two"},
                {"label": " ", "value": "tui:three"},
            ],
        });
        let pick = Pick::of(&sent).unwrap();
        let ask = pick.ask("pick-1".into());
        assert_eq!((ask.id.as_str(), ask.kind), ("pick-1", AskKind::Question));
        assert_eq!(ask.choices, [Choice::Accept, Choice::Decline]);
        let [question] = ask.questions.as_slice() else {
            panic!("one question: {:?}", ask.questions);
        };
        assert_eq!(
            (
                question.question.as_str(),
                question.header.as_str(),
                question.multi
            ),
            ("Which session to resume?", "Resume", false)
        );
        let labels: Vec<_> = question.options.iter().map(|o| o.label.as_str()).collect();
        // Two of one name are told apart; one with none goes by its value.
        assert_eq!(labels, ["Fix the build", "Fix the build (2)", "tui:three"]);
        assert_eq!(question.options[1].description, "web · 1d ago");
        let picked = |label: &str| pick.command(&[], &[vec![label.to_string()]]);
        assert_eq!(picked("Fix the build (2)").unwrap(), "/resume tui:two");
        assert_eq!(picked("tui:three").unwrap(), "/resume tui:three");
        // An app that sends the answer's words rather than its picks.
        assert_eq!(
            pick.command(&["Fix the build".into()], &[]).unwrap(),
            "/resume tui:one"
        );
        assert!(picked("Elsewhere").is_err());
        assert!(pick
            .command(&[], &[vec!["Fix the build".into(), "tui:three".into()]])
            .is_err());
        assert!(pick.command(&[], &[]).is_err());
        // No command of Soul's, or something not to be run with it: no list.
        for command in [
            json!("resume"),
            json!("/"),
            json!("/resume now"),
            json!(null),
        ] {
            let mut bad = sent.clone();
            bad["command"] = command;
            assert_eq!(Pick::of(&bad), None);
        }
        let mut bad = sent.clone();
        bad["options"][0]["value"] = json!("tui:one\n/clear");
        assert_eq!(Pick::of(&bad), None);
        bad["options"] = json!([]);
        assert_eq!(Pick::of(&bad), None);
    }

    #[test]
    fn a_list_offered_again_takes_the_older_off_and_comes_back_with_the_asks() {
        let mut file = tempfile::tempfile().unwrap();
        let out = Out::new(Box::new(file.try_clone().unwrap()));
        let pane: PaneState = serde_json::from_value(json!({
            "pane": 1, "session_key": "tui:one", "binding": "w/1",
            "active_run": null, "blocked": false,
        }))
        .unwrap();
        let mut chat = Chat::new(pane, Endpoint::nowhere());
        let list = json!({"text": "Sessions to resume", "pick": {
            "question": "Which session to resume?", "header": "Resume", "command": "/resume",
            "options": [{"label": "Fix the build", "description": "src", "value": "tui:two"}]}});
        chat.action_result(list.clone(), &out).unwrap();
        chat.action_result(list, &out).unwrap();
        let said = sent(&mut file);
        assert_eq!(said.len(), 3, "{said:?}");
        assert!(
            matches!(&said[0], Ev::Ask { ask } if ask.id == "pick-1"),
            "{said:?}"
        );
        assert_eq!(
            said[1],
            Ev::Resolved {
                id: "pick-1".into()
            }
        );
        assert!(
            matches!(&said[2], Ev::Ask { ask } if ask.id == "pick-2"),
            "{said:?}"
        );
        // An answer to the one taken off takes it off, and runs nothing.
        assert!(chat.picked_before("pick-1"));
        assert!(!chat.picked_before("pick-2"));
        assert!(!chat.picked_before("call_7"));
        // Asked again with the window's asks: a history read anew takes
        // every ask off the phone.
        chat.state(&out).unwrap();
        let said = sent(&mut file);
        assert!(
            matches!(said.last(), Some(Ev::Ask { ask }) if ask.id == "pick-2"),
            "{said:?}"
        );
        // A menu without a Dreamer says there is none.
        chat.action_result(json!({"models": [], "commands": []}), &out)
            .unwrap();
        let said = sent(&mut file);
        assert!(said.contains(&Ev::Dreamer { dreamer: None }), "{said:?}");
        // Any other answer leaves the Dreamer as it was.
        chat.action_result(json!({"text": "Done."}), &out).unwrap();
        let said = sent(&mut file);
        assert!(
            !said.iter().any(|ev| matches!(ev, Ev::Dreamer { .. })),
            "{said:?}"
        );
    }

    #[test]
    fn a_call_said_done_without_its_start_and_a_failed_compaction_still_show() {
        let mut file = tempfile::tempfile().unwrap();
        let out = Out::new(Box::new(file.try_clone().unwrap()));
        let mut stream = Stream {
            run: "r".into(),
            ..Default::default()
        };
        for p in [
            json!({"extra": {"kind": "compact_started"}}),
            json!({"extra": {"kind": "compact_failed", "message": "Automatic compaction failed."}}),
            json!({"extra": {"kind": "tool_call_completed",
                "permission_review": {"approved": false, "reason": "too risky"}},
                "tool_name": "exec_command", "tool_args": r#"{"cmd":"rm -rf /"}"#,
                "tool_output": "blocked", "is_error": true}),
        ] {
            stream.event(&out, &p, None).unwrap();
        }
        let said = sent(&mut file);
        assert_eq!(said.len(), 4, "{said:?}");
        assert_eq!(
            said[1],
            Ev::RemoveItems {
                ids: vec!["r-compacting".into()]
            }
        );
        assert_eq!(
            said[2],
            Ev::item(Item::Note {
                id: "r-notice-1".into(),
                note: NoteKind::Notice,
                text: "Automatic compaction failed.".into(),
            })
        );
        assert!(
            matches!(&said[3], Ev::Item { item: Item::Command { id, status: Status::Declined, .. }, partial: false }
                if id == "r-tool-0"),
            "{said:?}"
        );
    }

    #[test]
    fn a_result_shows_with_what_its_call_asked_whichever_page_it_is_on() {
        let call = |index: u64, id: &str, cmd: &str| {
            json!({"type": "assistant", "index": index, "text": "", "tool_calls": [
                {"call_id": id, "name": "exec_command", "arguments": format!(r#"{{"cmd":"{cmd}"}}"#)}]})
        };
        let result = |index: u64, id: &str| {
            json!({"type": "tool_result", "index": index, "call_id": id, "name": "exec_command",
                "output": "Process exited with code 0\nOutput:\nok", "is_error": false})
        };
        let command_of = |item: &Item| match item {
            Item::Command { command, .. } => command.clone(),
            Item::Tool { name, .. } => format!("tool {name}"),
            other => panic!("{other:?}"),
        };
        let mut calls = Calls::default();
        // The newest page: a result whose call is on the page before it, a
        // call answered on it, and one not answered yet.
        let newest = [
            result(5, "c1"),
            call(6, "c2", "make"),
            result(7, "c2"),
            call(8, "c3", "test"),
        ];
        let read: Vec<&Value> = newest.iter().collect();
        let asked = calls_in(&read);
        let items: Vec<Item> = read
            .iter()
            .flat_map(|r| calls.items(r, &asked, None))
            .collect();
        assert_eq!(
            items.iter().map(command_of).collect::<Vec<_>>(),
            ["tool exec_command", "make"]
        );
        calls.keep_asked(&read, &asked);
        // Its answer, read later.
        let later = result(9, "c3");
        let items = calls.items(&later, &HashMap::new(), None);
        assert_eq!(items.iter().map(command_of).collect::<Vec<_>>(), ["test"]);
        assert!(calls.asked.is_empty());
        // The page before: the first result again, now with its call.
        let older = [call(4, "c1", "build")];
        let read: Vec<&Value> = older.iter().collect();
        let asked = calls_in(&read);
        assert!(read
            .iter()
            .flat_map(|r| calls.items(r, &asked, None))
            .next()
            .is_none());
        let again = calls.answered_before(&asked, None);
        assert_eq!(again.len(), 1);
        assert_eq!(
            (again[0].id(), command_of(&again[0]).as_str()),
            ("msg-5", "build")
        );
        assert!(calls.unasked.is_empty());
    }

    #[test]
    fn what_the_person_did_not_write_shows_as_soul_shows_it() {
        let items = |record: Value| history_items(&record);
        assert!(items(json!({"type": "user", "index": 1, "shown": "hidden"})).is_empty());
        assert_eq!(
            items(json!({"type": "user", "index": 2, "shown": "report",
                "report": {"line": "Agent \"Count\" failed", "failed": true, "text": "No files"}})),
            [Item::Tool {
                id: "msg-2".into(),
                name: "agent_report".into(),
                detail: "Agent \"Count\" failed\n\nNo files".into(),
                status: Status::Failed,
                pictures: vec![],
            }]
        );
        assert_eq!(
            items(json!({"type": "user", "index": 3, "shown": "note",
                "text": "The goal is not met yet", "timestamp": 1})),
            [Item::Note {
                id: "msg-3".into(),
                note: NoteKind::Notice,
                text: "The goal is not met yet".into(),
            }]
        );
        // A Dreamer's report, shown as Soul's screen shows it: whole, long
        // as it is.
        let report = format!(
            "Dreamer: Since this morning\n\n{}",
            "- A finding.\n".repeat(400)
        );
        assert!(report.len() > 4000);
        assert!(matches!(
            &items(json!({"type": "user", "index": 5, "shown": "note", "text": "<dreamer-report>",
                "display_text": report}))[..],
            [Item::Note { text, .. }] if *text == report.trim()
        ));
        // From a Soul that does not say: the person's, as before.
        assert!(matches!(
            &items(json!({"type": "user", "index": 4, "text": "hello"}))[..],
            [Item::User { text, .. }] if text == "hello"
        ));
    }

    #[test]
    fn soul_keeps_seconds_or_milliseconds_and_an_unbelievable_time_is_none() {
        assert_eq!(
            kept_at(&json!({"timestamp": 1_764_800_000_u64})),
            Some(1_764_800_000)
        );
        assert_eq!(
            kept_at(&json!({"timestamp": 1_764_800_000_123_u64})),
            Some(1_764_800_000)
        );
        assert_eq!(kept_at(&json!({"timestamp": 1})), None);
        assert_eq!(kept_at(&json!({})), None);
    }

    #[test]
    fn soul_s_context_reads_as_the_phone_shows_it() {
        let snapshot = json!({
            "context_window_tokens": 200_000,
            "display_input_tokens": 50_000,
            "provider_input_tokens": 52_000,
            "autocompact_buffer_tokens": 40_000,
            "categories": [
                {"id": "system_prompt", "display_tokens": 3_000},
                {"id": "system_tools", "display_tokens": 9_000},
                {"id": "skills", "display_tokens": 1_000},
                {"id": "memory", "display_tokens": 500},
                {"id": "instruction_files", "display_tokens": 2_000},
                {"id": "messages", "display_tokens": 34_500},
                {"id": "something_new", "display_tokens": 0},
            ],
        });
        let totals = Usage {
            cache_read: Some(7),
            ..Default::default()
        };
        let context = context_of(&snapshot, totals.clone());
        assert_eq!(context.used, Some(52_000));
        assert_eq!(context.window, Some(200_000));
        // Soul's buffer shrinks as the context fills: no mark made of it.
        assert_eq!(context.compacts_at, None);
        assert_eq!(context.totals, totals);
        let part = |kind, tokens| ContextPart { kind, tokens };
        assert_eq!(
            context.parts,
            [
                part(PartKind::System, 3_000),
                part(PartKind::Tools, 9_000),
                part(PartKind::Instructions, 3_500),
                part(PartKind::Messages, 34_500),
            ]
        );
        // Before the first answer: Soul's own estimate, and nothing made up.
        let early = context_of(&json!({"display_input_tokens": 900}), Usage::default());
        assert_eq!(
            (early.used, early.window, early.compacts_at),
            (Some(900), None, None)
        );
    }

    #[test]
    fn question_selections_keep_punctuation_and_reject_ambiguous_legacy_answers() {
        let questions = [
            json!({"id":"q", "multi_select":true, "options":["Build", "then test", "Build, then test", "Ship"]}),
        ];
        let selected = vec!["Build, then test".to_string(), "Ship".to_string()];
        let expected = vec![json!({"id":"q", "selected":selected})];
        assert_eq!(
            question_replies(&questions, vec![], vec![selected]).unwrap(),
            expected
        );
        assert!(
            question_replies(&questions, vec!["Build, then test, Ship".into()], vec![]).is_err()
        );
        assert_eq!(
            legacy_selections(
                "Build, then test, Ship",
                &[json!("Build, then test"), json!("Ship")]
            )
            .unwrap(),
            ["Build, then test", "Ship"]
        );
    }

    #[test]
    fn a_large_history_stays_within_the_ssh_line_limit() {
        use std::io::{BufReader, Seek};
        let mut file = tempfile::tempfile().unwrap();
        let out = Out::new(Box::new(file.try_clone().unwrap()));
        let agents: Vec<_> = (0..100).map(|index| crate::TaskAgent {
            index, result_preview: Some("x".repeat(1800)), ..Default::default()
        }).collect();
        let runs = (0..crate::TASKS_KEPT).map(|id| TaskRun {
            run_id: id.to_string(), status: "completed".into(), agents: agents.clone(), ..Default::default()
        }).collect();
        send_tasks(&out, runs, true, crate::CHAT_LINE_BYTES).unwrap();
        assert!(file.metadata().unwrap().len() > crate::CHAT_LINE_BYTES as u64);
        file.rewind().unwrap();
        let mut restored = 0;
        for (i, line) in BufReader::new(file).lines().enumerate() {
            let line = line.unwrap();
            assert!(line.len() <= crate::CHAT_LINE_BYTES);
            let Ev::Tasks { runs, reset } = serde_json::from_str(&line).unwrap() else { panic!() };
            assert_eq!(reset, i == 0);
            for run in runs {
                assert_eq!(run.run_id, restored.to_string());
                assert_eq!(run.agents, agents);
                restored += 1;
            }
        }
        assert_eq!(restored, crate::TASKS_KEPT);
    }

    #[test]
    fn split_task_snapshot_and_updates_reassemble_across_reconnects() {
        use std::io::{Read, Seek};
        let mut file = tempfile::tempfile().unwrap();
        let out = Out::new(Box::new(file.try_clone().unwrap()));
        let mut run = TaskRun {
            run_id: "large".into(),
            status: "paused".into(),
            agents: (0..17).map(|index| crate::TaskAgent {
                index, label: "\"界".repeat(45), ..Default::default()
            }).collect(),
            phases: (0..24).map(|i| crate::TaskPhase {
                title: i.to_string(), detail: Some("\\中文".repeat(8))
            }).collect(),
            ..Default::default()
        };
        let old = TaskRun { run_id: "history".into(), status: "completed".into(), ..Default::default() };
        let budget = 800;
        send_tasks(&out, vec![old.clone(), run.clone()], true, budget).unwrap();
        let before = run.clone();
        for agent in &mut run.agents { agent.status = "completed".into(); }
        send_tasks(&out, vec![run.changes_since(&before).unwrap()], false, budget).unwrap();
        file.rewind().unwrap();
        let mut buffer = String::new();
        file.read_to_string(&mut buffer).unwrap();
        let events: Vec<_> = buffer.lines().map(|line| {
            assert!(line.len() <= budget);
            let Ev::Tasks { runs, reset } = serde_json::from_str(line).unwrap() else { panic!() };
            (runs, reset)
        }).collect();
        assert!(events.len() > 3);
        assert!(events[0].1 && events.iter().skip(1).all(|(_, reset)| !reset));
        let mut shown = HashMap::new();
        // A new initial reset must also recover from an interrupted batch.
        for (runs, reset) in events.iter().take(2).chain(&events) {
            if *reset { shown.clear(); }
            for r in runs {
                shown.entry(r.run_id.clone()).and_modify(|v: &mut TaskRun| v.merge(r.clone())).or_insert_with(|| r.clone());
            }
        }
        assert_eq!(shown["large"], run);
        assert_eq!(shown["history"], old);
    }

    #[test]
    fn a_workflow_run_goes_to_the_phone_without_its_prompts_and_cut_to_size() {
        let long = "é".repeat(TASK_TEXT);
        let run = json!({
            "run_id": "wf_1", "session_key": "s", "name": "thinkterm-web-review",
            "description": "Multi-dimension review", "status": "running",
            "phases": [{"title": "Review"}, {"title": "Verify", "detail": "each finding"}],
            "agents": [{
                "index": 0, "label": "review:reconnect", "phase": "Review", "status": "completed",
                "prompt": "a very long prompt", "model": "m", "work_id": "w", "attempt": 1,
                "tokens": 192000, "tool_calls": 12, "started_at_ms": 1, "finished_at_ms": 2,
                "result_preview": long,
            }],
            "logs": ["a", "b"], "started_at_ms": 1, "script_path": "/tmp/s.js", "output_tokens": 5,
        });
        let task = task_of(&run).unwrap();
        assert_eq!(
            (task.run_id.as_str(), task.status.as_str()),
            ("wf_1", "running")
        );
        assert_eq!(task.phases[1].detail.as_deref(), Some("each finding"));
        let agent = &task.agents[0];
        assert_eq!(
            (agent.tokens, agent.tool_calls, agent.phase.as_deref()),
            (Some(192_000), 12, Some("Review"))
        );
        let preview = agent.result_preview.as_deref().unwrap();
        assert!(preview.len() <= TASK_TEXT + '…'.len_utf8() && preview.ends_with('…'));
        let sent = serde_json::to_string(&Ev::Tasks {
            runs: vec![task],
            reset: false,
        })
        .unwrap();
        for gone in ["prompt", "logs", "script_path", "work_id", "session_key"] {
            assert!(!sent.contains(gone), "{gone} went along: {sent}");
        }
        assert!(task_of(&json!({"run_id": "wf_2"})).is_none(), "not a run");
    }

    #[test]
    fn a_run_is_told_whole_once_then_as_its_changes_and_let_go_as_it_ends() {
        let run = |status: &str, tokens: u64| TaskRun {
            run_id: "wf".into(),
            status: status.into(),
            agents: vec![crate::TaskAgent {
                index: 0,
                status: "running".into(),
                tokens: Some(tokens),
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut tasks = Tasks::default();
        assert!(!tasks.told(run("running", 1)).unwrap().partial);
        assert!(tasks.told(run("running", 1)).is_none(), "nothing changed");
        let next = tasks.told(run("running", 2)).unwrap();
        assert!(next.partial && next.agents.len() == 1);
        let end = tasks.told(run("completed", 2)).unwrap();
        assert!(end.partial && end.agents.is_empty() && end.status == "completed");
        assert!(tasks.shown.is_empty(), "an ended run is let go");
        // Told again after that, it goes whole.
        assert!(!tasks.told(run("completed", 2)).unwrap().partial);
        assert!(tasks.shown.is_empty());
    }
}
