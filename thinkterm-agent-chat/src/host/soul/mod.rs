//! The phone joins the live Soul session registered for this mux and pane.
use super::{files, head, now, read_line, Out, Target};
use crate::soul_gateway::{mux_name, Endpoint, Gateway, Input, PaneState};
use crate::{
    AgentState, Ask, AskKind, Attachment, Choice, CommandInfo, ContextInfo, ContextPart, Ev, Item,
    ModelChoice, NoteKind, Op, PartKind, Question, QuestionOption, Status, Usage,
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
                let mut next = Chat {
                    pane,
                    older: None,
                    total: 0,
                    replies: 0,
                    stream: Stream::default(),
                    endpoint: endpoint.clone(),
                    title: None,
                    shown: None,
                    run: None,
                    newest_said: None,
                    over: None,
                    speed: None,
                    worked: None,
                    ledger: None,
                    title_due: None,
                };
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
    /// A connection of its own for the usage ledger, which one watching a
    /// terminal may not ask for: opened once, kept.
    ledger: Option<Gateway>,
    /// When to read the conversation's name again: Soul writes it a while
    /// after the first answer, with a model call of its own.
    title_due: Option<Instant>,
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
        // When each item came about, said after the items; the newest of the
        // person's records; and the last item of the run under way.
        let mut times = Vec::new();
        let older = page == Page::Older;
        let mut read = |chat: &mut Chat, message: &Value| {
            let items = history_items(message);
            let secs = kept_at(message);
            if let Some(secs) = secs {
                times.extend(items.iter().map(|item| (item.id().to_owned(), secs)));
            }
            let index = message["index"].as_u64().unwrap_or_default();
            if !older {
                if message["type"] == "user" {
                    if let Some(secs) = secs {
                        chat.newest_said = Some((index, secs));
                    }
                } else if let (Some(run), Some(item)) = (chat.run.as_mut(), items.last()) {
                    if index >= run.from {
                        run.last = Some(item.id().to_owned());
                    }
                }
            }
            items
        };
        if page == Page::Refresh && start <= self.total && self.total <= total {
            // Append only new persisted records. In particular, keep any older pages the phone opened.
            let total_before = self.total;
            for message in messages
                .iter()
                .filter(|v| v["index"].as_u64().is_some_and(|i| i >= total_before))
            {
                for item in read(self, message) {
                    out.send(&Ev::item(item))?;
                }
            }
        } else {
            let items = messages.iter().flat_map(|m| read(self, m)).collect();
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
        if !times.is_empty() {
            out.send(&Ev::Times { times })?;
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

    /// How long until something is due: the conversation's name read again.
    fn until_due(&self) -> Duration {
        self.title_due.map_or(Duration::from_secs(30), |at| {
            at.saturating_duration_since(Instant::now())
        })
    }

    fn due(&mut self, gw: &mut Gateway, out: &Out) -> Result<()> {
        if self.title_due.is_some_and(|at| at <= Instant::now()) {
            self.title_due = None;
            self.session_changed(gw, out)?;
        }
        Ok(())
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
        let location = self
            .action(gw, json!({"kind":"working_directory"}))
            .unwrap_or_default();
        if let Some(cwd) = location["cwd"].as_str() {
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

    /// The session's tokens so far, from Soul's usage ledger. The ledger
    /// holds what the gateway has seen since it started. Soul counts cached
    /// input within input; the phone shows the two apart.
    fn totals(&mut self) -> Result<Usage> {
        if self.ledger.is_none() {
            self.ledger = Some(Gateway::connect(&self.endpoint)?);
        }
        let gw = self.ledger.as_mut().expect("ledger connection");
        let ledger = match gw.call(
            "usage.ledger",
            json!({"session_key": self.pane.session_key}),
        ) {
            Ok(ledger) => ledger,
            Err(err) => {
                // Dialled again the next time.
                self.ledger = None;
                return Err(err);
            }
        };
        // Nothing else is asked of this connection: let what it was told go.
        while let Ok(Some(_)) = gw.next(Duration::ZERO) {}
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
                // Another model may have another window.
                self.session_changed(gw, out)?;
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
}
