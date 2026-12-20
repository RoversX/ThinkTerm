//! The bridge, on the machine the pane lives on (`thinkterm cli agent
//! chat`): it finds the conversation of the agent in a pane, speaks that
//! agent's own interface, and tells the client what happens in this
//! crate's lines, reading the client's from stdin and writing its own to
//! stdout.

mod claude;
mod codex;
mod soul;
mod files;
mod http;
mod opencode;
pub mod pi;
mod rollout;
mod thumb;
use crate::ws;
pub use crate::process::Target;
use crate::process::{pane_env, pane_procs, listening_ports, connected_ports, environ_of, has_ended, is_mine, started_at, same_path, PaneProc};

use crate::{Ev, Need, Op, MAX_LINE};
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};

/// Puts ThinkTerm's chat mod into the Claude Code whose folder is `claude`
/// (`CLAUDE_CONFIG_DIR`, or `~/.claude`), or brings ours there up to date:
/// a Claude started from then on runs it from its start, so a phone's chat
/// with it connects without having it reload its plugins. Whether that
/// changed anything.
pub fn install_claude_mod(claude: &std::path::Path) -> anyhow::Result<bool> {
    claude::install_into(claude)
}

/// [`install_claude_mod`], only where ours is in place already: brought up
/// to date as ThinkTerm is, never put in where it is not -- a phone's first
/// chat with Claude, or `thinkterm skill setup`, puts it in.
pub fn refresh_claude_mod(claude: &std::path::Path) -> anyhow::Result<bool> {
    claude::refresh_in(claude)
}

/// How ThinkTerm's chat mod in the Claude Code whose folder is `claude`
/// is: "current", "outdated", "missing" or "someone else's".
pub fn claude_mod_state(claude: &std::path::Path) -> &'static str {
    claude::state_in(claude)
}

/// Takes ThinkTerm's chat mod out of the Claude Code whose folder is
/// `claude`; whether it was there.
pub fn remove_claude_mod(claude: &std::path::Path) -> anyhow::Result<bool> {
    claude::remove_from(claude)
}

/// What the bridge may do to the agent's pane, through the mux that owns
/// it: given by the CLI, which holds the connection to the mux.
pub trait PaneControl: Send {
    /// How the agent the chat is with is doing in the pane.
    fn agent(&self) -> AgentHere;
    /// The rows on the pane's screen, as text; none when they cannot be
    /// read.
    fn screen(&self) -> Option<Vec<String>>;
    /// Types `line` into the pane and presses Enter.
    fn type_line(&self, line: &str) -> anyhow::Result<()>;
    /// The pane's title, as the program in it last set it (OpenCode puts
    /// its conversation's name there); none when it cannot be read.
    fn title(&self) -> Option<String> {
        None
    }
}

/// How the agent the chat is with is doing in its pane, as the mux sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentHere {
    Resting,
    Working,
    /// There, doing it does not say what.
    Unknown,
    /// Not in the pane any more (it quit; the pane holds a shell, or
    /// another program).
    Gone,
}

/// Most of a history sent in one line: well under what either side takes
/// in ([`MAX_LINE`]), however long the conversation.
pub(crate) const HISTORY_BUDGET: usize = 4 << 20;

/// `items` as two: the older ones left out, and the newest that fit in
/// [`HISTORY_BUDGET`] as JSON (one at least, whatever its size: each part
/// of an item is cut short where it is made, so that history always goes
/// on).
pub(crate) fn split_history(items: Vec<crate::Item>) -> (Vec<crate::Item>, Vec<crate::Item>) {
    let keep = newest_fitting(&items);
    let mut items = items;
    let newest = items.split_off(items.len() - keep);
    (items, newest)
}

/// How many of the newest `items` fit in [`HISTORY_BUDGET`]: one at least.
fn newest_fitting(items: &[crate::Item]) -> usize {
    let mut size = 0;
    let mut keep = 0;
    for item in items.iter().rev() {
        let len = serde_json::to_string(item).map_or(0, |line| line.len() + 1);
        if size + len > HISTORY_BUDGET && keep > 0 {
            break;
        }
        size += len;
        keep += 1;
    }
    keep
}

/// The newest of `items` that fit in [`HISTORY_BUDGET`] as JSON, and
/// whether any older ones were left out to fit.
#[cfg(test)]
pub(crate) fn fit_history(items: Vec<crate::Item>) -> (Vec<crate::Item>, bool) {
    let (held, page) = split_history(items);
    (page, !held.is_empty())
}

/// Where the bridge's lines go, one JSON object a line, each flushed.
#[derive(Clone)]
pub struct Out(Arc<Mutex<Box<dyn Write + Send>>>);

impl Out {
    pub fn new(write: Box<dyn Write + Send>) -> Self {
        Self(Arc::new(Mutex::new(write)))
    }

    pub fn stdout() -> Self {
        Self::new(Box::new(io::stdout()))
    }

    pub fn send(&self, ev: &Ev) -> io::Result<()> {
        let line = serde_json::to_string(ev).map_err(io::Error::other)?;
        // The pictures in what is said and done go with small pictures of
        // them, made here beside their files.
        if line.contains("\"pictures\"") || line.contains("\"attachments\"") {
            return self.raw(&thumb::fill_line(&line));
        }
        self.raw(&line)
    }

    /// A line made elsewhere (by the Pi extension), passed on as it is.
    fn raw(&self, line: &str) -> io::Result<()> {
        let mut out = self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        out.write_all(line.as_bytes())?;
        out.write_all(b"\n")?;
        out.flush()
    }

    pub fn error(&self, need: Option<Need>, message: impl Into<String>) -> io::Result<()> {
        self.send(&Ev::Error {
            need,
            message: message.into(),
            can_load: false,
        })
    }

    pub fn refused(&self, message: impl Into<String>) -> io::Result<()> {
        self.send(&Ev::Refused {
            message: message.into(),
        })
    }
}

/// What reaches a bridge's loop: the client's side and the agent's.
pub(crate) enum Input<T> {
    Op(Op),
    ClientGone,
    Agent(T),
    AgentGone(String),
}

/// Where the agent works, as its bridge last learnt it (where it was
/// started, until it says): what a relative path a client asks to see
/// ([`Op::Open`]) is taken from, as the paths it is shown are made
/// relative to it.
#[derive(Clone, Default)]
pub(crate) struct Place(Arc<Mutex<Option<PathBuf>>>);

impl Place {
    pub(crate) fn new(at: Option<PathBuf>) -> Self {
        Place(Arc::new(Mutex::new(at)))
    }

    pub(crate) fn set(&self, at: &str) {
        *self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(at.into());
    }

    fn get(&self) -> Option<PathBuf> {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }
}

/// Reads the client's lines on a thread of their own. A line that is not
/// an op is skipped; the end of input ends the chat. A file asked for
/// ([`Op::Open`]) is answered here, the same for every agent, from `place`
/// when its path is relative: one at a time, on a thread of its own, so
/// that what else is asked does not wait on a large file and several
/// large ones are not read at once.
pub(crate) fn read_ops<T: Send + 'static>(mut reader: impl BufRead + Send + 'static, tx: mpsc::Sender<Input<T>>, out: Out, place: Place) {
    let (opens, asked) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for path in asked {
            let file = files::open(&path, place.get().as_deref());
            if let Err(err) = out.send(&Ev::File { file }) {
                log::debug!("agent chat: a file shown went nowhere: {err}");
                return;
            }
        }
    });
    std::thread::spawn(move || {
        while let Ok(Some(line)) = read_line(&mut reader) {
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<Op>(&line) {
                Ok(Op::Open { path }) => {
                    let _ = opens.send(path);
                }
                Ok(op) => {
                    if tx.send(Input::Op(op)).is_err() {
                        return;
                    }
                }
                Err(err) => log::warn!("agent chat: not an op: {err}"),
            }
        }
        let _ = tx.send(Input::ClientGone);
    });
}

/// One line, without its newline; `None` at the end. A line longer than
/// [`MAX_LINE`] is an error.
pub(crate) fn read_line(reader: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut line = Vec::new();
    loop {
        let (done, used) = {
            let buf = reader.fill_buf()?;
            if buf.is_empty() {
                return Ok((!line.is_empty()).then(|| String::from_utf8_lossy(&line).into_owned()));
            }
            match buf.iter().position(|&b| b == b'\n') {
                Some(at) => {
                    line.extend_from_slice(&buf[..at]);
                    (true, at + 1)
                }
                None => {
                    line.extend_from_slice(buf);
                    (false, buf.len())
                }
            }
        };
        reader.consume(used);
        if line.len() > MAX_LINE {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
        }
        if done {
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            return Ok(Some(String::from_utf8_lossy(&line).into_owned()));
        }
    }
}

/// Runs the chat for `target` until the client goes or the agent does.
/// `pane`, where the CLI can give it, lets the bridge type into the
/// agent's pane (to have it take its extension in).
pub fn run(
    target: Target,
    input: impl BufRead + Send + 'static,
    out: Out,
    pane: Option<Box<dyn PaneControl>>,
) -> anyhow::Result<()> {
    match target.agent.as_str() {
        "soul" => soul::run(&target, input, out),
        "codex" => codex::run(&target, input, out),
        // OMP (Oh My Pi) is a fork of Pi: the same extension speaks for it.
        "pi" | "omp" => pi::run(&target, input, out, pane),
        "opencode" => opencode::run(&target, input, out, pane),
        "claude" => claude::run(&target, input, out, pane),
        other => Ok(out.error(Some(Need::Unsupported), format!("no chat for the agent `{other}`"))?),
    }
}

/// A process that has exited may still be waiting for its parent to reap it.
fn alive(pid: u32) -> bool {
    let Ok(raw) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // Signal 0 checks without sending. EPERM means the process is there.
    let sent = unsafe { libc::kill(raw, 0) };
    (sent == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)) && !has_ended(pid)
}

/// Unix seconds now.
pub(crate) fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The tail of `text`: at most `max` bytes, cut at a line where it can.
pub(crate) fn tail(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    let cut = &text[start..];
    match cut.find('\n') {
        Some(at) if at + 1 < cut.len() => cut[at + 1..].to_string(),
        _ => cut.to_string(),
    }
}

/// Whether `text` names `name` after `sign` as a word of its own
/// (`$review`, `@review`): not inside a word, nor followed by more of a
/// name.
pub(crate) fn names_with(text: &str, sign: char, name: &str) -> bool {
    let mention = format!("{sign}{name}");
    text.match_indices(&mention).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + mention.len()..].chars().next();
        !before.is_some_and(|c| c.is_alphanumeric() || c == '_')
            && !after.is_some_and(|c| c.is_alphanumeric() || c == '-' || c == '_' || c == ':')
    })
}

/// The head of `text`: at most `max` bytes, on a character boundary.
pub(crate) fn head(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_read_whole_and_bounded() {
        let mut input = io::Cursor::new(b"one\r\ntwo\nthree".to_vec());
        assert_eq!(read_line(&mut input).unwrap().as_deref(), Some("one"));
        assert_eq!(read_line(&mut input).unwrap().as_deref(), Some("two"));
        assert_eq!(read_line(&mut input).unwrap().as_deref(), Some("three"));
        assert_eq!(read_line(&mut input).unwrap(), None);

        let mut long = io::Cursor::new(vec![b'x'; MAX_LINE + 2]);
        assert!(read_line(&mut long).is_err());
    }

    #[test]
    fn a_history_too_long_keeps_its_newest_items() {
        let item = |n: usize| crate::Item::Text {
            id: n.to_string(),
            text: "x".repeat(1 << 20),
        };
        let (kept, dropped) = fit_history((0..6).map(item).collect());
        assert!(dropped);
        assert_eq!(kept.iter().map(|i| i.id().to_string()).collect::<Vec<_>>(), ["3", "4", "5"]);
        let (kept, dropped) = fit_history(vec![item(0)]);
        assert!(!dropped && kept.len() == 1);
        // One larger than all the room is sent still, alone: history goes on.
        let huge = crate::Item::Text {
            id: "huge".into(),
            text: "x".repeat(HISTORY_BUDGET + 1),
        };
        let (kept, dropped) = fit_history(vec![item(0), huge]);
        assert!(dropped);
        assert_eq!(kept.iter().map(|i| i.id().to_string()).collect::<Vec<_>>(), ["huge"]);
    }

    #[test]
    fn tails_and_heads_keep_to_characters_and_lines() {
        assert_eq!(tail("short", 10), "short");
        assert_eq!(tail("first\nsecond\nthird", 12), "third");
        assert_eq!(head("汉字汉字", 4), "汉");
        assert_eq!(tail("汉字汉字", 4), "字");
    }
}
