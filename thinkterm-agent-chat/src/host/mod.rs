//! The bridge, on the machine the pane lives on (`thinkterm cli agent
//! chat`): it finds the conversation of the agent in a pane, speaks that
//! agent's own interface, and tells the client what happens in this
//! crate's lines, reading the client's from stdin and writing its own to
//! stdout.

mod claude;
mod codex;
// Compiled for the tests of every system, used on Windows.
#[cfg(any(windows, test))]
mod door;
#[cfg(unix)]
mod soul;
mod files;
mod http;
mod js;
mod opencode;
pub mod pi;
mod private;
mod rollout;
mod thumb;
use crate::ws;
pub use crate::process::Target;
pub use http::own_addresses;
use crate::process::{
    alive, connected_ports, folder_of, listening_ports, pane_env, pane_procs, program_of, runs_in,
    same_path, PaneProc, Watched,
};

use crate::{Ev, Need, Op, MAX_LINE};
use serde_json::Value;
use std::io::{self, BufRead, Write};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};

/// Puts ThinkTerm's chat mod into the Claude Code whose folder is `claude`
/// (`CLAUDE_CONFIG_DIR`, or `~/.claude`), or brings ours there up to date:
/// a Claude started from then on runs it from its start, so a phone's chat
/// with it connects without having it reload its plugins. Whether that
/// changed anything.
pub fn install_claude_mod(claude: &std::path::Path) -> anyhow::Result<bool> {
    ready_chat_dir(true)?;
    claude::install_into(claude)
}

/// Has the chat folder there, for this person alone, before an agent leaves
/// something in it: that one would make it as any other folder.
fn ready_chat_dir(required: bool) -> io::Result<()> {
    if let Err(err) = private::own_dir(&pi::chat_dir()) {
        if cfg!(windows) && required {
            return Err(err);
        }
        log::debug!("making the chat folder: {err}");
    }
    Ok(())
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
            item_id: None,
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

    /// Only called with the PID matched to this pane by the agent bridge.
    /// A non-local OSC 7 URL alone must never authorize a network share.
    fn use_process_folder(&self, pid: Option<u32>) {
        let cwd = pid.and_then(folder_of).filter(|path| path.is_absolute());
        *self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = cwd;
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
    if let Err(err) = ready_chat_dir(matches!(target.agent.as_str(), "pi" | "omp" | "claude")) {
        return Ok(out.error(None, format!("cannot protect the agent chat folder: {err}"))?);
    }
    match target.agent.as_str() {
        #[cfg(unix)]
        "soul" => soul::run(&target, input, out),
        "codex" => codex::run(&target, input, out),
        // OMP (Oh My Pi) is a fork of Pi: the same extension speaks for it.
        "pi" | "omp" => pi::run(&target, input, out, pane),
        "opencode" => opencode::run(&target, input, out, pane),
        "claude" => claude::run(&target, input, out, pane),
        other => Ok(out.error(Some(Need::Unsupported), format!("no chat for the agent `{other}`"))?),
    }
}

/// Whether the pane holds a program on this machine that may be its agent,
/// going by the names agents run under, and by what `node` and `bun` run.
pub fn runs_here(target: &Target) -> bool {
    let programs = match target.agent.as_str() {
        "codex" => codex::PROGRAMS,
        "pi" | "omp" => pi::PROGRAMS,
        "opencode" => opencode::PROGRAMS,
        "claude" => claude::PROGRAMS,
        _ => return false,
    };
    pane_procs(target, programs)
        .iter()
        .any(|proc| is_an_agent(&proc.argv))
}

/// Whether a program's arguments, its own name first, may be an agent's:
/// `node` and `bun` run any script, and those agents that are one.
fn is_an_agent(argv: &[String]) -> bool {
    /// Claude Code's package, and that of Pi and OMP.
    const PACKAGES: [&str; 2] = ["claude-code", "pi-coding-agent"];
    fn parts(path: &str) -> impl DoubleEndedIterator<Item = &str> {
        path.split(['/', '\\'])
    }
    let Some((program, args)) = argv.split_first() else {
        return false;
    };
    let name = parts(program)
        .next_back()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(name.strip_suffix(".exe").unwrap_or(&name), "node" | "bun") {
        return true;
    }
    let script = args.iter().find(|arg| !arg.starts_with('-'));
    script.is_some_and(|script| parts(script).any(|part| PACKAGES.contains(&part)))
}

/// The variable that names a person's own folder.
const HOME: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

/// The person's own folder.
fn home() -> PathBuf {
    std::env::var_os(HOME)
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Moves a file written aside to where it goes: one that cannot be (Windows
/// replaces none that a program holds open) does not stay beside it.
fn put_in_place(staged: &std::path::Path, file: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::Context;
    private::move_onto(staged, file)
        .inspect_err(|_| drop(std::fs::remove_file(staged)))
        .with_context(|| format!("putting {} in place", file.display()))
}

/// `path` as the system itself has it, its links followed. Windows says that
/// in a form of its own (`\\?\C:\a`), which programs do not read as the
/// folder they were given.
fn real_path(path: &std::path::Path) -> Option<PathBuf> {
    let real = std::fs::canonicalize(path).ok()?;
    #[cfg(windows)]
    if let Some(plain) = real.to_str().and_then(|real| real.strip_prefix(r"\\?\")) {
        return Some(match plain.strip_prefix(r"UNC\") {
            Some(share) => format!(r"\\{share}").into(),
            None => plain.into(),
        });
    }
    Some(real)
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

/// What a tool is given, all of it, as the question whether it may be used
/// shows it: who says yes to it has read what it is. Each part on a line of
/// its own under its name, even the only one.
pub(crate) fn all_given(name: &str, input: &Value) -> String {
    let given = given(input);
    if given.is_empty() {
        if input.is_null() || input.is_object() {
            return name.to_string();
        }
        return format!("{name}: {}", set_in(&said_whole(input)));
    }
    let mut body = name.to_string();
    for (key, value) in given {
        body.push('\n');
        body.push_str(&key);
        body.push_str(": ");
        body.push_str(&value);
    }
    body
}

/// The parts of what a tool is given, by their names, as they are shown:
/// no name or value reads as another part. A name that is not plain is in
/// quotes with its odd letters written out, and the lines of a value after
/// its first are set in.
pub(crate) fn given(input: &Value) -> Vec<(String, String)> {
    input
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, value)| !value.is_null())
        .map(|(key, value)| (named(key), set_in(&said_whole(value))))
        .collect()
}

fn said_whole(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_string)
}

/// A part's name as it is shown: as it is when it is plain, else in quotes
/// with what is not plain in it written out (`"a: b\n"`).
fn named(key: &str) -> String {
    let plain = !key.is_empty()
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
    if plain {
        key.to_string()
    } else {
        format!("\"{}\"", key.escape_debug())
    }
}

/// `text` with each line after its first set in by two spaces, so that none
/// of them reads as a part of its own (`url: …`). Whatever a screen may start
/// a line at is a line's end here: `\r`, and the separators of lines and
/// paragraphs.
fn set_in(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' if chars.peek() == Some(&'\n') => {}
            '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}' => {
                out.push_str("\n  ")
            }
            c => out.push(c),
        }
    }
    out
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
    fn a_matched_process_can_supply_an_unknown_folder() {
        let place = Place::new(None);
        let reader = place.clone();
        place.use_process_folder(Some(std::process::id()));
        if cfg!(any(windows, target_os = "linux")) {
            assert_eq!(reader.get(), Some(std::env::current_dir().unwrap()));
        }
        place.use_process_folder(None);
        assert_eq!(reader.get(), None);
    }

    #[test]
    fn what_node_and_bun_run_tells_an_agent_from_any_other_script() {
        let says = |line: &str| {
            let argv: Vec<String> = line.split('|').map(str::to_string).collect();
            is_an_agent(&argv)
        };
        for line in [
            "claude",
            r"C:\Users\me\.local\bin\claude.exe|--resume",
            r"node|C:\Users\me\AppData\Roaming\npm\node_modules\@anthropic-ai\claude-code\cli.js",
            r"C:\Program Files\nodejs\Node.exe|--no-warnings|C:/npm/node_modules/@anthropic-ai/claude-code/cli.js|-c",
            r"bun.exe|C:\Users\me\.bun\install\global\node_modules\@oh-my-pi\pi-coding-agent\dist\cli.js",
        ] {
            assert!(says(line), "{line}");
        }
        for line in [
            "node",
            "bun|run|dev",
            r"node|C:\src\claude-experiments\server.js",
            r"node|server.js|--root|C:\src\claude-code",
        ] {
            assert!(!says(line), "{line}");
        }
        assert!(!is_an_agent(&[]));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn an_agent_in_the_pane_is_told_from_one_elsewhere() {
        use std::os::unix::process::CommandExt;
        let dir = tempfile::tempdir().unwrap();
        let codex = dir.path().join("codex");
        std::os::unix::fs::symlink("/bin/sleep", &codex).unwrap();
        let mut running = std::process::Command::new(&codex)
            .arg0("sleep")
            .arg("60")
            .env("WEZTERM_PANE", "7")
            .spawn()
            .unwrap();
        let target = |pane, agent: &str| Target {
            pane,
            agent: agent.into(),
            ..Target::default()
        };
        // It has its name once it runs its own program.
        let seen = (0..100).any(|_| {
            std::thread::sleep(std::time::Duration::from_millis(20));
            runs_here(&target(7, "codex"))
        });
        let others = [target(8, "codex"), target(7, "claude"), target(7, "soul")]
            .map(|other| runs_here(&other));
        running.kill().unwrap();
        running.wait().unwrap();
        assert!(seen);
        assert_eq!(others, [false; 3]);
        assert!(!runs_here(&target(7, "codex")));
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
