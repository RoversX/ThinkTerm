//! The phone joins the live Soul session registered for this mux and pane.
use super::{files, head, read_line, Out, Target};
use crate::soul_gateway::{mux_name, Endpoint, Gateway, Input, PaneState};
use crate::{
    Ask, AskKind, Attachment, Choice, CommandInfo, Ev, Item, ModelChoice, NoteKind, Op, Question,
    QuestionOption, Status,
};
use anyhow::{bail, ensure, Context, Result};

use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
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
        Ok((Gateway::connect(&endpoint)?, mux_name(target)?))
    })();
    let (gw, mux) = match connection {
        Ok(connection) => connection,
        Err(err) => {
            out.error(Some(crate::Need::Unsupported), format!("Soul: {err:#}"))?;
            return Ok(());
        }
    };
    // A channel that breaks after attaching is redialled by the phone.
    bridge(target, input, &out, gw, mux)
}

fn bridge(
    target: &Target,
    mut input: impl BufRead + Send + 'static,
    out: &Out,
    mut gw: Gateway,
    mux: String,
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
        if let Err(err) = refresh(&mut chat, snapshot, &mut gw, out) {
            if gw.watch(&mux, Some(target.pane))?.pop().map(|p| p.binding) != binding {
                continue;
            }
            return Err(err);
        }
        loop {
            let wait = if let Some(chat) = chat.as_mut() {
                chat.stream.flush(out)?;
                chat.stream.wait()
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
                        if let Op::Send { text, attachments } = op.op {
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
) -> Result<()> {
    match snapshot {
        Some(pane) => {
            let same = chat.as_ref().is_some_and(|c| {
                c.pane.binding == pane.binding && c.pane.session_key == pane.session_key
            });
            if same {
                let chat = chat.as_mut().expect("matching live binding");
                let finished = chat.pane.active_run.is_some() && pane.active_run.is_none();
                let previous = std::mem::replace(&mut chat.pane, pane);
                if finished {
                    chat.clear_stream(out)?;
                    chat.history(gw, out, Page::Refresh)?;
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
                let mut next = Chat {
                    pane,
                    older: None,
                    total: 0,
                    replies: 0,
                    stream: Stream::default(),
                };
                out.send(&Ev::Binding {
                    id: next.identity(),
                    session_key: Some(next.pane.session_key.clone()),
                })?;
                let info = next.call(gw, "sessions.get", json!({}))?;
                out.send(&Ev::Hello {
                    agent: "soul".into(),
                    protocol: crate::PROTOCOL,
                    guessed: false,
                    title: info["title"].as_str().map(String::from),
                })?;
                next.history(gw, out, Page::Initial)?;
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
    tools: Vec<String>,
    pending: VecDeque<(String, String)>,
}

impl Stream {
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
                id: format!("{}-reason", self.run),
                text: self.reasoning.clone(),
            }))?;
        }
        if std::mem::take(&mut self.text_dirty) {
            out.send(&Ev::partial(Item::Text {
                id: format!("{}-reply", self.run),
                text: self.text.clone(),
            }))?;
        }
        self.sent = Some(Instant::now());
        Ok(())
    }
}

struct Chat {
    pane: PaneState,
    older: Option<u64>,
    total: u64,
    replies: u64,
    stream: Stream,
}

impl Chat {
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

    fn state(&self, out: &Out) -> Result<()> {
        out.send(&Ev::State {
            state: self.pane.state(),
            since: None,
        })?;
        for ask in self.pane.asks.iter().filter_map(ask_of) {
            out.send(&Ev::Ask { ask })?;
        }
        Ok(())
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
        if let Some(text) = value["text"].as_str() {
            self.replies += 1;
            out.send(&Ev::item(Item::Text {
                id: format!("action-{}", self.replies),
                text: text.to_owned(),
            }))?;
        }
        Ok(())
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
        if page == Page::Refresh && start <= self.total && self.total <= total {
            // Append only new persisted records. In particular, keep any older pages the phone opened.
            for message in messages
                .iter()
                .filter(|v| v["index"].as_u64().is_some_and(|i| i >= self.total))
            {
                for item in history_items(message) {
                    out.send(&Ev::item(item))?;
                }
            }
        } else {
            let items = messages.iter().flat_map(history_items).collect();
            self.older = (listed["has_more"] == true).then_some(start);
            out.send(&Ev::History {
                items,
                more: self.older.is_some(),
                reset: page != Page::Older,
            })?;
            if page != Page::Older {
                self.state(out)?;
            }
        }
        if page != Page::Older {
            self.total = total;
        }
        Ok(())
    }

    fn clear_stream(&mut self, out: &Out) -> Result<()> {
        let stream = std::mem::take(&mut self.stream);
        if !stream.run.is_empty() {
            let mut ids = stream.tools;
            ids.push(format!("{}-reply", stream.run));
            ids.push(format!("{}-reason", stream.run));
            out.send(&Ev::RemoveItems { ids })?;
        }
        Ok(())
    }

    fn stream_event(&mut self, gw: &mut Gateway, out: &Out, p: &Value) -> Result<()> {
        let Some(run) = p["run_id"].as_str() else {
            return Ok(());
        };
        let terminal = matches!(p["state"].as_str(), Some("Final" | "Aborted" | "Error"));
        if !terminal && self.pane.active_run.as_deref() != Some(run) {
            return Ok(());
        }
        if self.stream.run != run {
            self.clear_stream(out)?;
            self.stream = Stream {
                run: run.into(),
                ..Default::default()
            };
        }
        if terminal {
            self.clear_stream(out)?;
            self.history(gw, out, Page::Refresh)?;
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
        if let Some(text) = p["text"].as_str() {
            if p["extra"]["kind"] == "steered" {
                self.stream.text.clear();
            }
            append(&mut self.stream.text, text);
            self.stream.text_dirty = true;
        }
        if let Some(text) = p["reasoning"].as_str() {
            if p["extra"]["is_delta"] != true {
                self.stream.reasoning.clear();
            }
            append(&mut self.stream.reasoning, text);
            self.stream.reasoning_dirty = true;
        }
        if let Some(name) = p["tool_name"].as_str() {
            let done = p["extra"]["kind"] == "tool_call_completed";
            let id = if done {
                self.stream
                    .pending
                    .iter()
                    .position(|(n, _)| n == name)
                    .and_then(|i| self.stream.pending.remove(i))
                    .map(|(_, id)| id)
            } else {
                None
            }
            .unwrap_or_else(|| {
                let id = format!("{run}-tool-{}", self.stream.tools.len());
                self.stream.tools.push(id.clone());
                if !done {
                    self.stream.pending.push_back((name.to_owned(), id.clone()));
                }
                id
            });
            out.send(&Ev::item(Item::Tool {
                id,
                name: name.into(),
                detail: head(p["tool_output"].as_str().unwrap_or(""), 8192),
                status: if !done {
                    Status::Running
                } else if p["is_error"] == true {
                    Status::Failed
                } else {
                    Status::Done
                },
                pictures: vec![],
            }))?;
        }
        Ok(())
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
            Op::SetModel { model, effort } => {
                let result =
                    self.action(gw, json!({"kind":"model","model":model,"effort":effort}))?;
                self.action_result(result, out)?;
            }
            Op::Send { .. } => unreachable!("handled at submission"),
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

fn history_items(v: &Value) -> Vec<Item> {
    let Some(i) = v["index"].as_u64() else {
        return vec![];
    };
    let id = format!("msg-{i}");
    match v["type"].as_str() {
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
        Some("tool_result" | "virtual_tool_result") => vec![Item::Tool {
            id,
            name: string(v, "name"),
            detail: head(v["output"].as_str().unwrap_or(""), 8192),
            status: if v["is_error"] == true {
                Status::Failed
            } else {
                Status::Done
            },
            pictures: vec![],
        }],
        Some("compact_summary") => vec![Item::Note {
            id,
            note: NoteKind::Compacted,
            text: head(v["summary"].as_str().unwrap_or(""), 32 << 10),
        }],
        _ => vec![],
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
}
