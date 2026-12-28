//! Claude Code: ThinkTerm's mod (a plugin's hooks module, `claude/` in
//! this crate), inside the Claude Code that runs in the pane, leaves a note
//! in the chat folder (one per Claude process) and looks there once a
//! second for a bridge listening for it. A mod cannot listen; it can only
//! ask, over HTTP, so the bridge listens on a Unix socket of its own (on
//! Windows a port: `door.rs`) and the mod talks to it: it posts what
//! happens in the session, long-polls for what to do, and, while a
//! permission prompt or a question waits, for the answer. The mod tells
//! the session's own shapes; they are turned into this crate's here.
//!
//! The mod goes into Claude Code's skills folder, from where Claude Code
//! loads it as a plugin: a session started from then on has it, and one
//! running already takes it in on `/reload-plugins`.

#[cfg(any(windows, test))]
use super::door::{
    self, Connection, Door, Key, Stranger, Strangers, Until, SHOWN_WITHIN, TOLD_WITHIN,
};
use super::files::said_of_write;
use super::http::read_line_within;
use super::opencode::{brief, capped, cut, file_edit, look, questions_of, shown};
use super::{
    alive, all_given, head, home, read_ops, runs_in, same_path, split_history, tail, AgentHere,
    Input, Out, PaneControl, Target, Watched,
};
use crate::{
    paths, AgentState, Ask, AskKind, Attachment, Choice, CommandInfo, CommandKind, ContextInfo,
    ContextPart, Done, Ev, Item, LookKind, ModelChoice, Need, NoteKind, Op, PartKind, Question,
    QuestionOption, Status, UsageLimit, PROTOCOL,
};
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
#[cfg(any(windows, test))]
use std::net::TcpStream;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
#[cfg(windows)]
use uds_windows::UnixStream;

/// How long a page of history asked for is waited on before it may be
/// asked for again.
const HISTORY_WAIT: Duration = Duration::from_secs(20);

/// Only a Windows bridge listens on a port. A Unix socket needs no
/// network permission. Select by the host that installs the mod.
fn manifest(windows: bool) -> &'static str {
    const BASE: &str = include_str!("../../claude/thinkterm-chat/.claude-plugin/plugin.json");
    if !windows {
        return BASE;
    }
    static WINDOWS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    WINDOWS.get_or_init(|| {
        let mut plugin: Value = serde_json::from_str(BASE).expect("bundled Claude manifest");
        plugin["network"]["hosts"] = json!(["127.0.0.1"]);
        serde_json::to_string_pretty(&plugin).expect("JSON value") + "\n"
    })
}

fn mod_files() -> [(&'static str, &'static str); 3] {
    [
        (".claude-plugin/plugin.json", manifest(cfg!(windows))),
        ("hooks/hooks.json", include_str!("../../claude/thinkterm-chat/hooks/hooks.json")),
        ("hooks/register.ts", MODULE),
    ]
}
const MODULE: &str = include_str!("../../claude/thinkterm-chat/hooks/register.ts");
/// The mod's folder in Claude Code's skills folder.
const MOD_NAME: &str = "thinkterm-chat";
/// How every version of the hooks module begins: a folder whose module
/// does not is someone else's, and left alone.
const MARK: &str = "// ThinkTerm chat mod";
/// What Claude Code runs as: its own program, or Node or Bun.
pub(super) const PROGRAMS: &[&str] = &["claude", "claude.exe", "node", "bun"];

/// How long a mod is waited for to link, once its bridge listens: it looks
/// once a second.
const HELLO_WAIT: Duration = Duration::from_secs(8);
/// How long a mod that linked may go without a word before it is taken
/// for gone: it asks for work at least every 20 seconds.
const QUIET: Duration = Duration::from_secs(60);
/// How long an op the mod asks for is held, waiting for one.
const OPS_WAIT: Duration = Duration::from_secs(20);
/// How long a bridge that ends gives the mod to take what waits for it.
const LAST_WAIT: Duration = Duration::from_secs(1);
// An outstanding permission poll on another bridge can take three
// seconds if it began before this phone connected.
const LAST_ANSWER_WAIT: Duration = Duration::from_secs(4);
/// How long nothing is taken where a connection could not be, as with too
/// many files open.
const ACCEPT_AGAIN: Duration = Duration::from_millis(50);
/// How long Claude Code started again in the pane is waited for.
const SWITCH_WAIT: Duration = Duration::from_secs(5);
/// How long a load typed into the pane is waited on before another is typed.
const LOADING: Duration = Duration::from_secs(10);
/// How often words still being written are sent as far as they go.
const WRITING_EVERY: Duration = Duration::from_millis(150);
/// How the end of a file is named that the mod leaves beside a port's
/// (`door::left`).
pub(super) const LEFT: &str = ".ev";
/// The most a request from the mod may carry.
const MAX_BODY: usize = 48 << 20;
/// The most of its head a request may have.
const MAX_HEAD: usize = 64 << 10;
/// Rows of history read when a chat opens, and the most ever read.
const ROWS_FIRST: usize = 400;
const ROWS_MOST: usize = 4096;

const OUTPUT_KEPT: usize = 6 << 10;
const TEXT_KEPT: usize = 256 << 10;
const DETAIL_KEPT: usize = 300;
const ASK_KEPT: usize = 16 << 10;
/// What is told of what a yes for the session lets pass, at most: it is read
/// right over the answers, where no more has room.
const REMEMBERED_KEPT: usize = 300;

/// How hard Claude can think, in `/effort`'s words.
const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Commands that open something only the terminal shows (a picker, a
/// panel, a dialog) or that act on the terminal itself: the phone does
/// not offer them, and says so when one is typed.
const TERMINAL_COMMANDS: [&str; 46] = [
    "add-dir",
    "agents",
    "background",
    "branch",
    "bug",
    "cd",
    "color",
    "config",
    "copy",
    "doctor",
    "exit",
    "export",
    "feedback",
    "focus",
    "fork",
    "heapdump",
    "help",
    "hooks",
    "ide",
    "keybindings",
    "list-agents",
    "login",
    "logout",
    "mcp",
    "memory",
    "mobile",
    "output-style",
    "passes",
    "permissions",
    "plugin",
    "powerup",
    "pro-trial-expired",
    "radio",
    "resume",
    "rewind",
    "sandbox",
    "scroll-speed",
    "setup-bedrock",
    "setup-vertex",
    "status",
    "statusline",
    "stickers",
    "tasks",
    "terminal-setup",
    "theme",
    "tui",
];

/// Claude Code's own folder: `CLAUDE_CONFIG_DIR` as the Claude in the pane
/// has it, where that can be seen, else as the bridge has it.
fn claude_dir(target: &Target) -> PathBuf {
    let set = super::pane_env(target, PROGRAMS, "CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from));
    match set.filter(|dir| !dir.as_os_str().is_empty()) {
        Some(dir) => dir,
        None => home().join(".claude"),
    }
}

/// Where the mod goes: a plugin in Claude Code's skills folder.
pub fn mod_dir(target: &Target) -> PathBuf {
    claude_dir(target).join("skills").join(MOD_NAME)
}

/// Whether the mod is in place, of any version.
pub fn installed(target: &Target) -> bool {
    module_in(&mod_dir(target)).is_some_and(|text| text.starts_with(MARK))
}

fn module_in(dir: &Path) -> Option<String> {
    std::fs::read_to_string(dir.join("hooks").join("register.ts")).ok()
}

/// Puts the mod into Claude Code, or brings an older one of ours up to
/// date; one as new or newer is left as it is. A Claude started from now
/// on has it; a running one takes it in on `/reload-plugins`.
pub fn install(target: &Target) -> Result<PathBuf> {
    install_in(&claude_dir(target))
}

/// [`install`], into the Claude Code whose folder is `claude`, ahead of any
/// chat: a Claude started from then on runs the mod from its start, and a
/// phone's chat with it needs no `/reload-plugins`. Whether ours is in
/// place as written now and was not before.
pub(super) fn install_into(claude: &Path) -> Result<bool> {
    let dir = claude.join("skills").join(MOD_NAME);
    let current = || {
        mod_files()
            .iter()
            .all(|(name, text)| std::fs::read_to_string(dir.join(name)).is_ok_and(|now| now == *text))
    };
    if current() {
        return Ok(false);
    }
    install_in(claude)?;
    Ok(current())
}

/// [`install_into`], only where ours is in place already: one of an older
/// ThinkTerm is brought up to date (Claude takes an edited mod in by
/// itself), and none is put where there was none -- or where the person
/// took it out. A phone's first chat with Claude puts it in.
pub(super) fn refresh_in(claude: &Path) -> Result<bool> {
    let ours = module_in(&claude.join("skills").join(MOD_NAME)).is_some_and(|text| text.starts_with(MARK));
    if !ours {
        return Ok(false);
    }
    install_into(claude)
}

/// How the mod in the Claude Code whose folder is `claude` is, in the
/// words `thinkterm skill status` uses.
pub(super) fn state_in(claude: &Path) -> &'static str {
    let dir = claude.join("skills").join(MOD_NAME);
    match module_in(&dir) {
        None => "missing",
        Some(text) if !text.starts_with(MARK) => "someone else's",
        Some(_) if mod_files().iter().all(|(name, text)| std::fs::read_to_string(dir.join(name)).is_ok_and(|now| now == *text)) => "current",
        Some(_) => "outdated",
    }
}

/// Takes ours out of the Claude Code whose folder is `claude`; another
/// plugin by the name is left alone. Whether there was one of ours.
pub(super) fn remove_from(claude: &Path) -> Result<bool> {
    let dir = claude.join("skills").join(MOD_NAME);
    match module_in(&dir) {
        Some(text) if text.starts_with(MARK) => {
            // Our files, and the folders they leave empty: anything put
            // beside them stays, and its folders with it.
            for (name, _) in mod_files() {
                let file = dir.join(name);
                match std::fs::remove_file(&file) {
                    Ok(()) => {}
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => return Err(err).with_context(|| format!("removing {}", file.display())),
                }
                let mut folder = file.parent();
                while let Some(at) = folder.filter(|at| at.starts_with(&dir)) {
                    if std::fs::remove_dir(at).is_err() {
                        break;
                    }
                    folder = at.parent();
                }
            }
            Ok(true)
        }
        Some(_) => bail!("{} is someone else's", dir.display()),
        None => Ok(false),
    }
}

fn install_in(claude: &Path) -> Result<PathBuf> {
    if !claude.is_dir() {
        bail!("{} is not there: is Claude Code installed?", claude.display());
    }
    let dir = claude.join("skills").join(MOD_NAME);
    match module_in(&dir) {
        Some(text) if !text.starts_with(MARK) => bail!("{} is someone else's", dir.display()),
        // A newer one of ours is kept; one as new but not as written (a copy
        // changed by hand, a build that did not raise the version) is put
        // right.
        Some(text) if version_of(&text) > version_of(MODULE) => return Ok(dir),
        Some(_) => {}
        None if dir.read_dir().is_ok_and(|mut entries| entries.next().is_some()) => {
            bail!("{} is someone else's", dir.display())
        }
        None => {}
    }
    for (name, text) in mod_files() {
        let file = dir.join(name);
        if std::fs::read_to_string(&file).is_ok_and(|now| now == text) {
            continue;
        }
        let parent = file.parent().context("a file with no folder")?;
        std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        let staged = parent.join(format!(".{}.{}", name.rsplit('/').next().unwrap_or(name), std::process::id()));
        std::fs::write(&staged, text).with_context(|| format!("writing {}", staged.display()))?;
        super::put_in_place(&staged, &file)?;
    }
    Ok(dir)
}

/// The version a hooks module's text says it is (`MOD_VERSION`); 0 for
/// none.
fn version_of(text: &str) -> u32 {
    text.lines()
        .take(40)
        .find_map(|line| {
            let rest = line.trim().strip_prefix("const MOD_VERSION = ")?;
            rest.trim_end_matches(';').trim().parse().ok()
        })
        .unwrap_or(0)
}

/// A session's name as the mod tells it: none when it has none.
fn title_of(said: &Value) -> Option<String> {
    said.as_str().map(str::trim).filter(|title| !title.is_empty()).map(str::to_string)
}

/// The version of ours in Claude Code's folder, which a reload would take in.
fn version_in_folder(target: &Target) -> u32 {
    module_in(&mod_dir(target))
        .filter(|text| text.starts_with(MARK))
        .map_or(0, |text| version_of(&text))
}

/// The note a mod leaves.
#[derive(Clone, Debug, Deserialize)]
struct Note {
    pid: u32,
    pane: u64,
    #[serde(default)]
    mux_socket: Option<String>,
    /// Claude Code's version.
    #[serde(default)]
    claude: String,
    /// The variable that names a proxy, which keeps the mod from a port.
    #[serde(default)]
    proxy: Option<String>,
}

/// The note of the Claude running in the pane, if one is alive there: the
/// newest, should several be.
fn find(dir: &Path, target: &Target) -> Option<Note> {
    let mut found: Option<(std::time::SystemTime, Note)> = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !(name.starts_with("claude-") && name.ends_with(".json")) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(entry.path()) else {
            continue;
        };
        let Ok(note) = serde_json::from_str::<Note>(&text) else {
            continue;
        };
        let modified = entry
            .metadata()
            .and_then(|m| m.modified())
            .unwrap_or(std::time::UNIX_EPOCH);
        if note.pane != target.pane || !runs_in(note.pid, note.pane, modified) {
            continue;
        }
        // Pane ids are a mux's own: with both sockets known, they must be one.
        if let (Some(ours), Some(theirs)) = (&target.mux_socket, &note.mux_socket) {
            if !same_path(ours, theirs) {
                continue;
            }
        }
        if found.as_ref().is_none_or(|(newest, _)| modified > *newest) {
            found = Some((modified, note));
        }
    }
    found.map(|(_, note)| note)
}

pub fn run(target: &Target, input: impl BufRead + Send + 'static, out: Out, pane: Option<Box<dyn PaneControl>>) -> Result<()> {
    // Put in where it is not, brought up to date where it is older: a
    // Claude started from now on has it.
    let _ = install(target);
    let pane = pane.as_deref();
    let (tx, rx) = mpsc::channel::<Input<Piece>>();
    // Where Claude works, once its mod says: what the paths it is shown
    // are made relative to.
    let place = super::Place::new(target.cwd.clone());
    read_ops(input, tx.clone(), out.clone(), place.clone());
    let dir = super::pi::chat_dir();
    let mut note = match find(&dir, target) {
        Some(note) => note,
        None => match offer(target, pane, &rx, &out)? {
            Some(note) => note,
            None => return Ok(()),
        },
    };
    loop {
        match relay(target, &place, &dir, &note, &tx, &rx, &out, pane)? {
            Ended::Client => return Ok(()),
            Ended::Agent(why) => {
                // Started again in the pane (`claude --resume`): the chat
                // goes on with it.
                let until = Instant::now() + SWITCH_WAIT;
                let again = loop {
                    if let Some(found) = find(&dir, target).filter(|found| found.pid != note.pid) {
                        break Some(found);
                    }
                    if Instant::now() >= until {
                        break None;
                    }
                    std::thread::sleep(Duration::from_millis(250));
                };
                match again {
                    Some(found) => note = found,
                    None => {
                        out.error(None, why)?;
                        return Ok(());
                    }
                }
            }
        }
    }
}

/// Has Claude in the pane take its plugins in anew: `/reload-plugins`,
/// typed as a person would -- only while it rests, and only into an empty
/// field, as the command would be added to what is typed there.
fn load(pane: &dyn PaneControl) -> std::result::Result<(), String> {
    let command = crate::reload_command("claude");
    match pane.agent() {
        AgentHere::Gone => return Err("Claude is not running in this pane any more".into()),
        AgentHere::Working => return Err("Claude is working: load it once it rests".into()),
        AgentHere::Resting | AgentHere::Unknown => {}
    }
    match pane.screen().as_deref().and_then(field_empty) {
        Some(true) => pane.type_line(command).map_err(|err| format!("{err:#}")),
        Some(false) => Err("something is typed in Claude's field: send or clear it, then load".into()),
        None => Err(format!("type {command} in Claude")),
    }
}

/// Whether Claude's field is empty, as its screen shows it: the rows
/// between the last two rules (it draws its field between two lines of
/// `─`), but for its `❯` sign. None where the screen shows no such field.
fn field_empty(rows: &[String]) -> Option<bool> {
    let rule = |row: &String| {
        let row = row.trim();
        row.chars().count() >= 8 && row.chars().all(|c| c == '─')
    };
    let rules: Vec<usize> = rows.iter().enumerate().filter(|(_, row)| rule(row)).map(|(at, _)| at).collect();
    let [.., above, below] = rules[..] else {
        return None;
    };
    if below <= above + 1 {
        return None;
    }
    let field = &rows[above + 1..below];
    if !field.first()?.trim_start().starts_with(['❯', '>']) {
        return None;
    }
    Some(field.iter().all(|row| row.trim().trim_start_matches(['❯', '>']).trim().is_empty()))
}

/// How often a pane whose Claude runs no mod is looked at again.
const LOOK_AGAIN: Duration = Duration::from_millis(500);
/// How many loads are typed by themselves, in all: a Claude that takes
/// none of them has something else in the way, and the person is asked.
const LOAD_TRIES: u32 = 2;

/// What a load made by itself comes to, as things are now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoadStep {
    /// The mod is not in Claude Code's folder: it is put in first.
    Install,
    /// Claude rests with its field empty: the load is typed now.
    Type,
    /// The load waits, for this.
    Wait(crate::LoadWait),
    /// Nothing more is done by itself: the person is asked.
    Ask,
}

/// A load the bridge makes by itself, while the phone has the chat open --
/// the bridge goes when the chat closes. Typed only while Claude rests and
/// its field is empty, so that nothing typed there is touched; once, and
/// again only once that came to nothing in [`LOADING`]; [`LOAD_TRIES`]
/// times at most.
#[derive(Debug, Default)]
struct AutoLoad {
    tries: u32,
    typed: Option<Instant>,
    given_up: bool,
    /// Looks in a row that found Claude resting with its field empty: the
    /// load is typed on the second, so that someone typing at the desk is
    /// seen before it is typed over them.
    quiet: u32,
}

impl AutoLoad {
    /// What to do now, the mod in place or not (`installed`), the pane
    /// typed into or not (`can_type`), with Claude doing `agent` and its
    /// field empty, not, or not to be seen (`field`).
    fn step(&mut self, installed: bool, can_type: bool, agent: AgentHere, field: Option<bool>, now: Instant) -> LoadStep {
        if !installed {
            return LoadStep::Install;
        }
        if !can_type || self.given_up || agent == AgentHere::Gone {
            return LoadStep::Ask;
        }
        if self.typed.is_some_and(|at| now.duration_since(at) < LOADING) {
            return LoadStep::Wait(crate::LoadWait::Typed);
        }
        if self.tries >= LOAD_TRIES {
            self.given_up = true;
            return LoadStep::Ask;
        }
        let step = match (agent, field) {
            (AgentHere::Working, _) => LoadStep::Wait(crate::LoadWait::Turn),
            (_, Some(true)) if self.quiet >= 1 => LoadStep::Type,
            (_, Some(true)) => LoadStep::Wait(crate::LoadWait::Typed),
            (_, Some(false)) => LoadStep::Wait(crate::LoadWait::Field),
            (_, None) => LoadStep::Wait(crate::LoadWait::Screen),
        };
        self.quiet = if field == Some(true) && agent != AgentHere::Working { self.quiet + 1 } else { 0 };
        step
    }

    fn typed(&mut self, now: Instant) {
        self.tries += 1;
        self.typed = Some(now);
        self.quiet = 0;
    }

    /// The person asked for it (the card's Load): all over again.
    fn again(&mut self) {
        *self = Self::default();
    }
}

/// No mod answers in this pane: have Claude take it in, by itself -- put
/// into Claude Code's folder first where it is not -- and go on to the chat
/// once Claude runs it. While that waits, the chat is told what for; only
/// once nothing more can be done by itself is the person asked.
fn offer(target: &Target, pane: Option<&dyn PaneControl>, rx: &mpsc::Receiver<Input<Piece>>, out: &Out) -> Result<Option<Note>> {
    let message = "no ThinkTerm plugin is running in this Claude Code (it needs Claude Code 2.1.300 or newer, with plugins allowed)";
    // The card, for what the person can do, as things are now: Claude gone
    // from the pane, the mod in place or not, why it could not be put in.
    let card = |agent: AgentHere, why: Option<String>| -> Ev {
        let need = match (installed(target), agent == AgentHere::Gone) {
            (_, true) => Need::Unsupported,
            (true, false) => Need::PiRestart,
            (false, false) => Need::PiExtension,
        };
        Ev::Error {
            need: Some(need),
            message: why.unwrap_or_else(|| message.into()),
            can_load: need == Need::PiRestart && pane.is_some(),
        }
    };
    let mut load = AutoLoad::default();
    // What the chat was last told, so that nothing is said twice -- and a
    // card that changed (Claude left the pane, another reason) is said again.
    let mut said: Option<String> = None;
    let mut install_failed: Option<String> = None;
    let mut looked: Option<Instant> = None;
    loop {
        // The pane is looked at once a second: a mux round trip or two.
        if looked.map_or(true, |at| at.elapsed() >= Duration::from_secs(1)) {
            looked = Some(Instant::now());
            let agent = pane.map_or(AgentHere::Unknown, |pane| pane.agent());
            let field = match agent {
                AgentHere::Resting | AgentHere::Unknown => pane.and_then(|pane| pane.screen()).as_deref().and_then(field_empty),
                _ => None,
            };
            // A mod that could not be put in waits for the person's Install.
            let mut step = match install_failed {
                Some(_) => LoadStep::Ask,
                None => load.step(installed(target), pane.is_some(), agent, field, Instant::now()),
            };
            if step == LoadStep::Install {
                step = match install(target) {
                    Ok(_) => load.step(true, pane.is_some(), agent, field, Instant::now()),
                    Err(err) => {
                        install_failed = Some(format!("{err:#}"));
                        LoadStep::Ask
                    }
                };
            }
            if step == LoadStep::Type {
                let command = crate::reload_command("claude");
                step = match pane.map(|pane| pane.type_line(command)) {
                    Some(Ok(())) => {
                        load.typed(Instant::now());
                        LoadStep::Wait(crate::LoadWait::Typed)
                    }
                    _ => {
                        load.given_up = true;
                        LoadStep::Ask
                    }
                };
            }
            let ev = match step {
                LoadStep::Wait(wait) => Ev::Loading { wait },
                _ => card(agent, install_failed.clone()),
            };
            let line = serde_json::to_string(&ev).unwrap_or_default();
            if said.as_deref() != Some(line.as_str()) {
                said = Some(line);
                out.send(&ev)?;
            }
        }
        match rx.recv_timeout(LOOK_AGAIN) {
            Ok(Input::Op(Op::Install)) => {
                install_failed = None;
                match install(target) {
                    Ok(_) => {
                        load.again();
                        said = None;
                        looked = None;
                    }
                    Err(err) => out.refused(format!("{err:#}"))?,
                }
            }
            // The card's Load: tried again, as at first.
            Ok(Input::Op(Op::Reload)) => {
                if !load.typed.is_some_and(|at| at.elapsed() < LOADING) {
                    load.again();
                    said = None;
                    looked = None;
                }
            }
            Ok(Input::Op(_)) => out.refused("Claude's chat is not running")?,
            Ok(Input::ClientGone | Input::AgentGone(_)) | Err(RecvTimeoutError::Disconnected) => return Ok(None),
            Ok(Input::Agent(_)) | Err(RecvTimeoutError::Timeout) => {}
        }
        if let Some(note) = find(&super::pi::chat_dir(), target) {
            return Ok(Some(note));
        }
    }
}

/// What comes from the mod: the events it posted, by the copy of the
/// module that posted them (a reload of the mod is another copy).
enum Piece {
    Events(String, Vec<Value>),
}

enum Ended {
    Client,
    Agent(String),
}

/// One op waiting for the mod, and the copy of the module it went to.
struct Slot {
    seq: u64,
    op: Value,
    to: Option<String>,
}

/// What the bridge and the mod's requests share.
#[derive(Default)]
struct Shared {
    name: Name,
    ops: Vec<Slot>,
    seq: u64,
    /// The copies of the module that asked, in the order they first did: the
    /// last is the one loaded; the others a reload replaced.
    copies: Vec<String>,
    /// Answers the phone gave, by ask, until the mod takes them.
    answers: HashMap<String, Value>,
    /// Asks answered or dropped elsewhere: a mod holding one lets go.
    gone: HashSet<String>,
    /// When the mod was last heard from.
    seen: Option<Instant>,
    /// The starts of posts whose rest is still to come, each by the copy
    /// that posts it.
    pieces: HashMap<String, Pieces>,
    /// How many of the mod's requests are being answered.
    asking: usize,
    /// The bridge ends: the mod is told, once it has what waits for it.
    closing: bool,
    /// It has: nothing more is listened for.
    closed: bool,
}

impl Shared {
    /// Either /ops or /answer returning closed makes the plugin drop
    /// the entire link, including polls for other permission prompts.
    fn drained(&self) -> bool {
        self.ops.is_empty() && self.answers.is_empty()
    }
}

/// How many copies of the module are waited for at a time with the rest of a
/// post: there are two for a moment, as one is loaded.
const COPIES_POSTING: usize = 4;

/// What came so far of a post that takes several requests.
struct Pieces {
    next: usize,
    body: Vec<u8>,
}

/// A request of the mod's that is being answered, until this is dropped.
struct Asking<'a>(&'a Link);

impl<'a> Asking<'a> {
    fn new(link: &'a Link) -> Self {
        lock(link).asking += 1;
        Self(link)
    }
}

impl Drop for Asking<'_> {
    fn drop(&mut self) {
        lock(self.0).asking -= 1;
        self.0 .1.notify_all();
    }
}

/// What tells this from all else the mod links to, before it and after, a
/// bridge whose process had the same number too: the ops are counted from 1
/// for each, and the mod knows by it which it did already.
struct Name(String);

impl Default for Name {
    fn default() -> Self {
        static NAMED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        let since = since.unwrap_or_default().as_nanos();
        let nth = NAMED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self(format!("{:x}-{since:x}-{nth:x}", std::process::id()))
    }
}

type Link = Arc<(Mutex<Shared>, Condvar)>;

fn lock(link: &Link) -> std::sync::MutexGuard<'_, Shared> {
    link.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Hands the mod an op, in order: it takes it on its next ask.
fn enqueue(link: &Link, op: Value) {
    let mut shared = lock(link);
    shared.seq += 1;
    let seq = shared.seq;
    shared.ops.push(Slot { seq, op, to: None });
    link.1.notify_all();
}

/// The ops for `copy`, once there are any or `wait` is over; `gone` for a
/// copy a newer one replaced, which asks no more, and `closed` for the last
/// time, once it took them all and the bridge ends. What it acknowledged
/// (`ack`) is done with; what went to an older copy, which a reload ended
/// before it said it took it, goes again.
fn take_ops(link: &Link, copy: &str, ack: u64, wait: Duration) -> Value {
    let mut shared = lock(link);
    shared.seen = Some(Instant::now());
    if !shared.copies.iter().any(|known| known == copy) {
        shared.copies.push(copy.to_string());
    }
    if shared.copies.last().map(String::as_str) != Some(copy) {
        return json!({ "gone": true });
    }
    shared.ops.retain(|slot| !(slot.seq <= ack && slot.to.as_deref() == Some(copy)));
    // What went out and was not acknowledged never came (an answer lost,
    // or another copy's): it goes again.
    for slot in shared.ops.iter_mut() {
        slot.to = None;
    }
    // A newer copy, waiting meanwhile, is woken to look again.
    link.1.notify_all();
    let until = Instant::now() + wait;
    loop {
        if shared.closed || (shared.closing && shared.drained()) {
            return json!({ "closed": true });
        }
        if shared.copies.last().map(String::as_str) != Some(copy) {
            return json!({ "gone": true });
        }
        let fresh: Vec<Value> = shared
            .ops
            .iter_mut()
            .filter(|slot| slot.to.is_none())
            .map(|slot| {
                slot.to = Some(copy.to_string());
                let mut op = slot.op.clone();
                op["seq"] = json!(slot.seq);
                op
            })
            .collect();
        let now = Instant::now();
        if !fresh.is_empty() || now >= until {
            return json!({ "bridge": shared.name.0, "ops": fresh });
        }
        shared = link.1.wait_timeout(shared, until - now).unwrap_or_else(|p| p.into_inner()).0;
    }
}

/// The phone's answer to `key`, once it gives one, the ask is gone, the
/// bridge ends (the ask waits on, for another), or `wait` is over.
fn take_answer(link: &Link, key: &str, wait: Duration) -> Value {
    let mut shared = lock(link);
    shared.seen = Some(Instant::now());
    let until = Instant::now() + wait;
    loop {
        if shared.closed {
            return json!({ "closed": true });
        }
        if let Some(answer) = shared.answers.remove(key) {
            link.1.notify_all();
            return json!({ "answer": answer });
        }
        if shared.gone.contains(key) {
            return json!({ "gone": true });
        }
        if shared.closing && shared.drained() {
            return json!({ "closed": true });
        }
        let now = Instant::now();
        if now >= until {
            return json!({});
        }
        shared = link.1.wait_timeout(shared, until - now).unwrap_or_else(|p| p.into_inner()).0;
    }
}

/// A request from the mod, one to a connection: its head.
#[derive(Debug, Default)]
struct Request {
    method: String,
    path: String,
    query: HashMap<String, String>,
    /// How long the body after it is.
    length: usize,
    /// Over a port (`door.rs`): what is asked, as it came, what shows that
    /// it is the mod's, and the word its answer is to be proven with.
    #[cfg(any(windows, test))]
    asked: String,
    #[cfg(any(windows, test))]
    shown: String,
    #[cfg(any(windows, test))]
    word: String,
}

fn read_request(reader: &mut impl BufRead) -> std::io::Result<Request> {
    let bad = |what: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, what.to_string());
    let mut left = MAX_HEAD;
    let mut line = || -> std::io::Result<String> {
        let mut line = Vec::new();
        let read = read_line_within(reader, &mut line, left)?;
        left -= read;
        match read {
            0 => Err(bad("cut short")),
            _ => Ok(String::from_utf8_lossy(&line).trim_end().to_string()),
        }
    };
    let first = line()?;
    let mut words = first.split_whitespace();
    let method = words.next().ok_or_else(|| bad("no method"))?.to_string();
    let target = words.next().ok_or_else(|| bad("no path"))?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut request = Request {
        #[cfg(any(windows, test))]
        asked: format!("{method} {target}"),
        method,
        path: path.to_string(),
        query: query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .map(|(k, v)| (k.to_string(), unescape(v)))
            .collect(),
        ..Request::default()
    };
    loop {
        let header = line()?;
        if header.is_empty() {
            return Ok(request);
        }
        let Some((name, value)) = header.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => request.length = value.parse().map_err(|_| bad("bad length"))?,
            #[cfg(any(windows, test))]
            "x-thinkterm-shown" => request.shown = value.to_string(),
            #[cfg(any(windows, test))]
            "x-thinkterm-word" => request.word = value.to_string(),
            _ => {}
        }
    }
}

/// The body of a request, `length` bytes; none, read past, when that is
/// more than one may carry.
fn read_body(reader: &mut impl BufRead, length: usize) -> std::io::Result<Option<Vec<u8>>> {
    if length > MAX_BODY {
        std::io::copy(&mut reader.take(length as u64), &mut std::io::sink())?;
        return Ok(None);
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    Ok(Some(body))
}

/// A query value with its `%XX` escapes undone.
fn unescape(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match bytes[at] {
            b'%' if at + 2 < bytes.len() => match (hex(bytes[at + 1]), hex(bytes[at + 2])) {
                (Some(hi), Some(lo)) => {
                    out.push((hi * 16 + lo) as u8);
                    at += 3;
                    continue;
                }
                _ => out.push(b'%'),
            },
            b'+' => out.push(b' '),
            b => out.push(b),
        }
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Answers a request; over a port, with what `proof` makes of the status and
/// the body, which shows whose answer it is.
fn respond(
    stream: &mut impl Write,
    status: u16,
    body: &Value,
    proof: Option<&dyn Fn(u16, &str) -> String>,
) -> std::io::Result<()> {
    let body = body.to_string();
    let reason = match status {
        200 => "OK",
        403 => "Forbidden",
        413 => "Payload Too Large",
        _ => "Not Found",
    };
    let proof = proof
        .map(|proof| format!("x-thinkterm-proof: {}\r\n", proof(status, &body)))
        .unwrap_or_default();
    // In one piece: a port holds a second small one back for a while.
    let answer = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n{proof}connection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(answer.as_bytes())?;
    stream.flush()
}

/// A post's body, whole: Claude Code lets a mod's request be only so long,
/// so a longer one comes in several, `part` counting them from 0 and `more`
/// on all but the last. None while there is more to come; an error for one
/// too long, or that does not go on from the last. The mod sends a post so
/// only where it was answered that its `parts` are put together here.
fn put_together(
    link: &Link,
    copy: &str,
    request: &Request,
    body: Vec<u8>,
) -> std::result::Result<Option<Vec<u8>>, ()> {
    let Some(part) = request
        .query
        .get("part")
        .and_then(|part| part.parse::<usize>().ok())
    else {
        return Ok(Some(body));
    };
    let mut shared = lock(link);
    let mut whole = match shared.pieces.remove(copy) {
        _ if part == 0 => Vec::new(),
        Some(pieces) if pieces.next == part => pieces.body,
        _ => return Err(()),
    };
    if whole.len() + body.len() > MAX_BODY {
        return Err(());
    }
    whole.extend(body);
    if !request.query.contains_key("more") {
        return Ok(Some(whole));
    }
    // Of copies that reloads ended nothing more is waited for.
    if shared.pieces.len() >= COPIES_POSTING {
        shared.pieces.clear();
    }
    let pieces = Pieces {
        next: part + 1,
        body: whole,
    };
    shared.pieces.insert(copy.to_string(), pieces);
    Ok(None)
}

/// Answers one request of the mod's, whose body is next to read: the
/// status, and what it is told.
fn answer(
    request: &Request,
    body: Option<Vec<u8>>,
    link: &Link,
    tx: &mpsc::Sender<Input<Piece>>,
) -> (u16, Value) {
    let too_large = || (413, json!({ "too_large": true }));
    let Some(body) = body else {
        return too_large();
    };
    let copy = request.query.get("copy").cloned().unwrap_or_default();
    match (request.method.as_str(), request.path.as_str()) {
        ("POST", "/ev") => {
            lock(link).seen = Some(Instant::now());
            let taken = (200, json!({ "parts": true }));
            let body = match put_together(link, &copy, request, body) {
                Ok(Some(body)) => body,
                Ok(None) => return taken,
                Err(()) => return too_large(),
            };
            let posted = super::js::read(&body).unwrap_or_else(|err| {
                log::warn!("agent chat: what Claude's mod told is not JSON: {err}");
                Value::Null
            });
            let copy = posted["copy"].as_str().unwrap_or_default().to_string();
            let events = posted["events"].as_array().cloned().unwrap_or_default();
            let _ = tx.send(Input::Agent(Piece::Events(copy, events)));
            taken
        }
        ("GET", "/ops") => {
            let ack = request.query.get("ack").and_then(|n| n.parse().ok()).unwrap_or(0);
            (200, take_ops(link, &copy, ack, OPS_WAIT))
        }
        ("GET", "/answer") => {
            let key = request.query.get("key").cloned().unwrap_or_default();
            let wait = request.query.get("wait").and_then(|n| n.parse().ok()).unwrap_or(20u64).min(30);
            (200, take_answer(link, &key, Duration::from_secs(wait)))
        }
        _ => (404, json!({ "unknown": request.path })),
    }
}

/// Answers what comes over the bridge's socket, which only this person
/// can open.
#[cfg(unix)]
fn serve_socket(
    mut stream: UnixStream,
    link: &Link,
    tx: &mpsc::Sender<Input<Piece>>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let request = read_request(&mut reader)?;
    let _asking = Asking::new(link);
    let body = read_body(&mut reader, request.length)?;
    let (status, told) = answer(&request, body, link, tx);
    respond(&mut stream, status, &told, None)
}

/// Answers what comes over the bridge's port, which anyone on this computer
/// can connect to, or the socket beside it: what does not show the key is
/// told that this is the bridge, and no more. `file` says where the port is,
/// and what is told over it is in files beside that (`door::left`).
#[cfg(any(windows, test))]
fn serve_door(
    mut stream: impl Connection,
    key: &Key,
    file: &Path,
    stranger: Stranger,
    link: &Link,
    tx: &mpsc::Sender<Input<Piece>>,
) -> std::io::Result<()> {
    stream.write_within(TOLD_WITHIN)?;
    let mut reader = BufReader::new(Until::new(stream.again()?, SHOWN_WITHIN));
    let request = read_request(&mut reader)?;
    let proof = |status, body: &str| key.proof(&request.word, status, body);
    if !key.admits(&request.shown, &request.word, &request.asked) {
        let status = if request.path == "/proof" { 200 } else { 403 };
        return respond(&mut stream, status, &json!({}), Some(&proof));
    }
    drop(stranger);
    let _asking = Asking::new(link);
    reader.get_mut().wait(TOLD_WITHIN);
    let body = match request.query.get("file") {
        Some(name) => door::left(file, name, MAX_BODY)?,
        None => read_body(&mut reader, request.length)?,
    };
    let (status, told) = answer(&request, body, link, tx);
    respond(&mut stream, status, &told, Some(&proof))
}

/// What the bridge listens on, gone with it.
struct Listening {
    /// The socket, or the file that says the port, and the socket beside it.
    files: Vec<PathBuf>,
    link: Link,
    /// Connects, for the listening thread to see that this is gone.
    wake: Box<dyn Fn() + Send>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        // The mod takes what waits for it, and is told that this ends:
        // it asks nothing more here then, where another may listen soon.
        let wait = if lock(&self.link).answers.is_empty() {
            LAST_WAIT
        } else {
            LAST_ANSWER_WAIT
        };
        say_goodbye(&self.link, wait);
        // The listening thread waits for a connection: one wakes it, to
        // find it is closed and end, letting its socket go.
        (self.wake)();
        for file in self.files.iter().chain(&left_beside(&self.files)) {
            // Windows may hold a socket's for as long as it is listened on,
            // which it is for a moment more.
            for _ in 0..20 {
                match std::fs::remove_file(file) {
                    Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                        std::thread::sleep(Duration::from_millis(10))
                    }
                    _ => break,
                }
            }
        }
    }
}

/// Has the mod take what waits for it and hear that the bridge ends, for no
/// longer than `wait`; then nothing more is listened for.
fn say_goodbye(link: &Link, wait: Duration) {
    let mut shared = lock(link);
    shared.closing = true;
    link.1.notify_all();
    // One that asks for work comes for it again within that time.
    let here = shared.seen.is_some_and(|at| at.elapsed() < OPS_WAIT + wait);
    let until = Instant::now() + wait;
    loop {
        // A permission reply can precede the plugin's first /ops poll.
        let waits = !shared.answers.is_empty() || (here && !shared.ops.is_empty());
        let now = Instant::now();
        if now >= until || (shared.asking == 0 && !waits) {
            shared.closed = true;
            link.1.notify_all();
            return;
        }
        shared = link
            .1
            .wait_timeout(shared, until - now)
            .unwrap_or_else(|p| p.into_inner())
            .0;
    }
}

/// What the mod left beside a port's file for a request that did not come.
fn left_beside(files: &[PathBuf]) -> Vec<PathBuf> {
    let Some(file) = files
        .first()
        .filter(|file| file.extension().is_some_and(|end| end == "port"))
    else {
        return Vec::new();
    };
    let named = file.with_extension("");
    let start = format!(
        "{}.",
        named.file_name().unwrap_or_default().to_string_lossy()
    );
    let beside = file.parent().and_then(|dir| std::fs::read_dir(dir).ok());
    beside
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with(&start) && name.ends_with(LEFT)
        })
        .map(|entry| entry.path())
        .collect()
}

/// Takes connections on a thread of their own until the chat is closed,
/// each served by what `serving` makes for it: none leaves it unanswered.
fn take_connections<S, F>(
    connections: impl Iterator<Item = std::io::Result<S>> + Send + 'static,
    link: &Link,
    serving: impl Fn(S) -> Option<F> + Send + 'static,
) where
    F: FnOnce() -> std::io::Result<()> + Send + 'static,
{
    let link = link.clone();
    std::thread::spawn(move || {
        for stream in connections {
            if lock(&link).closed {
                return;
            }
            let stream = match stream {
                Ok(stream) => stream,
                Err(err) => {
                    log::debug!("claude chat: a connection not taken: {err}");
                    std::thread::sleep(ACCEPT_AGAIN);
                    continue;
                }
            };
            let Some(serve) = serving(stream) else {
                continue;
            };
            std::thread::spawn(move || {
                if let Err(err) = serve() {
                    log::debug!("claude chat: a request of the mod's: {err}");
                }
            });
        }
    });
}

/// Listens for the mod of the Claude whose note this is: a socket of its
/// own in the chat folder (on Windows a port, and a file that says it),
/// which the mod finds by its name.
fn listen(dir: &Path, note: &Note, tx: &mpsc::Sender<Input<Piece>>) -> Result<Listening> {
    super::private::own_dir(dir).with_context(|| format!("creating {}", dir.display()))?;
    forget_stale(dir);
    let path = dir.join(format!("claude-{}-{}", note.pid, std::process::id()));
    #[cfg(unix)]
    return listen_on_socket(path.with_extension("sock"), tx);
    #[cfg(windows)]
    listen_on_port(path.with_extension("port"), tx)
}

#[cfg(unix)]
fn listen_on_socket(path: PathBuf, tx: &mpsc::Sender<Input<Piece>>) -> Result<Listening> {
    let _ = std::fs::remove_file(&path);
    let listener =
        UnixListener::bind(&path).with_context(|| format!("listening on {}", path.display()))?;
    let _ = std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600));
    let link = Link::default();
    let (served, tx) = (link.clone(), tx.clone());
    // Owned by the thread, so that the socket goes with it.
    let connections = std::iter::from_fn(move || Some(listener.accept().map(|(stream, _)| stream)));
    take_connections(connections, &link, move |stream| {
        let (link, tx) = (served.clone(), tx.clone());
        Some(move || serve_socket(stream, &link, &tx))
    });
    let at = path.clone();
    let wake = Box::new(move || drop(UnixStream::connect(&at)));
    Ok(Listening {
        files: vec![path],
        link,
        wake,
    })
}

#[cfg(any(windows, test))]
fn listen_on_port(path: PathBuf, tx: &mpsc::Sender<Input<Piece>>) -> Result<Listening> {
    let Door {
        port,
        at,
        socket,
        key,
    } = Door::open(&path)?;
    let link = Link::default();
    let door = (Arc::new(key), path.clone());
    let ports = std::iter::from_fn(move || Some(port.accept().map(|(stream, _)| stream)));
    take_door(ports, &link, tx, &door);
    let mut files = vec![path];
    if let Some((socket, path)) = socket {
        let sockets = std::iter::from_fn(move || Some(socket.accept().map(|(stream, _)| stream)));
        take_door(sockets, &link, tx, &door);
        files.push(path);
    }
    let beside = files.get(1).cloned();
    let wake = Box::new(move || {
        drop(TcpStream::connect_timeout(&at, Duration::from_secs(1)));
        drop(beside.as_ref().map(UnixStream::connect));
    });
    Ok(Listening { files, link, wake })
}

/// Takes connections that are to show the key of the port that `door` names
/// the file of. Strangers are counted for each way in alone: those at the
/// port, which any program reaches, leave the socket open to the mod.
#[cfg(any(windows, test))]
fn take_door<S: Connection + Send + 'static>(
    connections: impl Iterator<Item = std::io::Result<S>> + Send + 'static,
    link: &Link,
    tx: &mpsc::Sender<Input<Piece>>,
    door: &(Arc<Key>, PathBuf),
) {
    let (served, tx, (key, file)) = (link.clone(), tx.clone(), door.clone());
    let strangers = Strangers::default();
    take_connections(connections, link, move |stream| {
        let stranger = strangers.one_more()?;
        let (link, tx, key, file) = (served.clone(), tx.clone(), key.clone(), file.clone());
        Some(move || serve_door(stream, &key, &file, stranger, &link, &tx))
    });
}

/// Sockets (or a port's files, and what a mod left beside them) of bridges
/// that are gone (killed), taken away so no mod keeps trying them; and the
/// notes of Claude processes that are gone.
fn forget_stale(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if let Some(pid) = name.strip_prefix("claude-").and_then(|n| n.strip_suffix(".json")) {
            if pid.parse::<u32>().is_ok_and(|pid| !alive(pid)) {
                let _ = std::fs::remove_file(entry.path());
            }
            continue;
        }
        let Some((rest, end)) = name
            .strip_prefix("claude-")
            .and_then(|name| name.split_once('.'))
        else {
            continue;
        };
        if !(["sock", "port", "unix"].contains(&end) || end.ends_with(LEFT)) {
            continue;
        }
        let Some(bridge) = rest.rsplit('-').next().and_then(|pid| pid.parse::<u32>().ok()) else {
            continue;
        };
        if bridge != std::process::id() && !alive(bridge) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn relay(
    target: &Target,
    place: &super::Place,
    dir: &Path,
    note: &Note,
    tx: &mpsc::Sender<Input<Piece>>,
    rx: &mpsc::Receiver<Input<Piece>>,
    out: &Out,
    pane: Option<&dyn PaneControl>,
) -> Result<Ended> {
    let claude = Watched::new(note.pid);
    let listening = match listen(dir, note, tx) {
        Ok(listening) => listening,
        Err(err) => {
            out.error(None, format!("{err:#}"))?;
            return Ok(Ended::Client);
        }
    };
    let mut chat = Chat::new(out.clone(), listening.link.clone(), target.cwd.as_ref().map(|p| p.display().to_string()));
    chat.place = place.clone();
    let started = Instant::now();
    let mut told_silent = false;
    let mut loading: Option<Instant> = None;
    loop {
        let wait = if chat.writing.is_empty() { Duration::from_secs(1) } else { WRITING_EVERY };
        match rx.recv_timeout(wait) {
            Ok(Input::Op(Op::Install)) => match install(target) {
                Ok(_) => out.send(&Ev::Done { what: Done::Installed })?,
                Err(err) => out.refused(format!("{err:#}"))?,
            },
            // Nothing newer to take in, or a load typed a moment ago.
            Ok(Input::Op(Op::Reload)) if chat.hello && chat.version >= version_in_folder(target) => {}
            Ok(Input::Op(Op::Reload)) if loading.is_some_and(|at| at.elapsed() < LOADING) => {}
            Ok(Input::Op(Op::Reload)) => {
                let loaded = match pane {
                    Some(pane) => load(pane),
                    None => Err(format!("type {} in Claude", crate::reload_command("claude"))),
                };
                match loaded {
                    Ok(()) => loading = Some(Instant::now()),
                    Err(why) => out.refused(why)?,
                }
            }
            Ok(Input::Op(op)) => chat.op(op)?,
            Ok(Input::Agent(Piece::Events(copy, events))) => {
                for event in &events {
                    chat.event(&copy, event, target)?;
                }
            }
            Ok(Input::ClientGone) | Err(RecvTimeoutError::Disconnected) => return Ok(Ended::Client),
            Ok(Input::AgentGone(why)) => return Ok(Ended::Agent(why)),
            Err(RecvTimeoutError::Timeout) => {}
        }
        chat.write_on()?;
        if !claude.runs() {
            return Ok(Ended::Agent("Claude Code quit".into()));
        }
        let seen = lock(&listening.link).seen;
        match seen {
            // The mod reloads (a new copy links in a second or two) or was
            // taken out: after a while without a word, it is gone.
            Some(at) if at.elapsed() > QUIET => {
                out.error(Some(Need::PiRestart), "the ThinkTerm plugin in Claude Code stopped answering")?;
                return Ok(Ended::Client);
            }
            None if !told_silent && started.elapsed() > HELLO_WAIT => {
                told_silent = true;
                let why = note
                    .proxy
                    .as_ref()
                    .map(|by| format!(": a proxy is set in {by}; have NO_PROXY name 127.0.0.1"));
                out.send(&Ev::Error {
                    need: Some(Need::PiRestart),
                    message: format!(
                        "the ThinkTerm plugin in Claude Code {} does not answer{}",
                        if note.claude.is_empty() {
                            "?"
                        } else {
                            &note.claude
                        },
                        why.unwrap_or_default()
                    ),
                    can_load: pane.is_some(),
                })?;
            }
            _ => {}
        }
    }
}

/// Words being written, as far as they came.
struct Writing {
    id: String,
    thinking: bool,
    text: String,
    /// When they were last sent as far as they went.
    sent: Option<Instant>,
}

/// A permission prompt or a question, as shown, and what the mod needs
/// to answer it.
struct Waiting {
    ask: Ask,
    /// The questions as asked, for the answers to name them.
    questions: Vec<String>,
    /// The mod holds it, so the phone's answer counts.
    held: bool,
}

struct Chat {
    out: Out,
    link: Link,
    cwd: Option<String>,
    /// The mod said hello.
    hello: bool,
    /// The copy of the module that said hello last.
    copy: String,
    /// The running mod's version.
    version: u32,
    /// The session and model refusal known when the phone queued a send.
    session: Option<String>,
    model_ack: Option<String>,
    /// Since when the turn has been running.
    since: Option<u64>,
    state: Option<AgentState>,
    asks: Vec<Waiting>,
    /// Words being written, by `(turn, step, block)`.
    writing: HashMap<(String, u64, u64), Writing>,
    /// The blocks of the step being answered, in the order they came:
    /// what the rows kept for them are matched to, so a row's words
    /// replace the ones written as they came.
    blocks: VecDeque<(u64, &'static str)>,
    step: Option<(String, u64)>,
    /// Calls of this chat's time, by id: their tool and what they were asked.
    tools: HashMap<String, (String, Value)>,
    /// What the tool kept of a call, and its error, as the mod told it.
    results: HashMap<String, (Value, Option<String>)>,
    /// A call's result as the model reads it, and whether it is an error.
    ended: HashMap<String, (String, bool)>,
    /// The pictures a call gave back (a screenshot a tool took), kept as
    /// files, by call id.
    shots: HashMap<String, Vec<Attachment>>,
    /// Where Claude works, for the files a client asks to see.
    place: super::Place,
    last_item: Option<String>,
    /// History older than what was sent, for the next ask.
    held: Vec<Item>,
    /// Rows the last history read asked for.
    asked: usize,
    /// The session may hold more rows than were read.
    more: bool,
    /// The oldest item sent.
    oldest: Option<String>,
    /// An older page is being read.
    paging: bool,
    /// History asked for, not come yet: what happens meanwhile waits.
    reading: Option<Instant>,
    compactions: u64,
    /// The Claude Code model row's choices, and the model in use.
    models: Option<(Vec<String>, String, String)>,
    effort: Option<String>,
    /// Things said here not taken by Claude yet, in that order.
    waiting_words: VecDeque<Words>,
    last_said: HistoryPosition,
    sent: u64,
}

/// Before the first reply to a history request the conversation might
/// contain older copies of the very same prompt.
#[derive(Clone)]
enum HistoryPosition {
    Unknown,
    Empty,
    After(String),
}

/// Something said here that Claude has not taken yet.
struct Words {
    /// The bridge's submission ID. The phone may already have its own row.
    id: String,
    client_id: Option<String>,
    receipt: Receipt,
    said: String,
    /// The newest row of what was said when this was: its own comes after.
    after: HistoryPosition,
}

// Claude echoes only text. If several identical sends are pending, pair
// the echo with the ID from prompt.submit, whichever arrives first.
#[derive(PartialEq)]
enum Receipt {
    Pending,
    Accepted,
    // One echo for this text, not yet assigned to a phone row.
    Echoed,
}

/// Whether `text`, a row's, is what was `said` here.
fn same_words(said: &str, text: &str, cut_units: Option<u64>) -> bool {
    // A complete message (including one from an older plugin) must match
    // in full. The live and history limits differ, and a length alone
    // cannot tell us whether either limit was reached.
    match cut_units {
        None => said.trim() == text.trim(),
        Some(units) => !text.is_empty() && said.len() > text.len()
            && said.starts_with(text) && said.encode_utf16().count() as u64 == units,
    }
}

impl Chat {
    fn new(out: Out, link: Link, cwd: Option<String>) -> Self {
        Self {
            out,
            link,
            cwd,
            hello: false,
            copy: String::new(),
            version: 0,
            session: None,
            model_ack: None,
            since: None,
            state: None,
            asks: Vec::new(),
            writing: HashMap::new(),
            blocks: VecDeque::new(),
            step: None,
            tools: HashMap::new(),
            results: HashMap::new(),
            ended: HashMap::new(),
            shots: HashMap::new(),
            place: super::Place::default(),
            last_item: None,
            held: Vec::new(),
            asked: 0,
            more: false,
            oldest: None,
            paging: false,
            reading: None,
            compactions: 0,
            models: None,
            effort: None,
            waiting_words: VecDeque::new(),
            last_said: HistoryPosition::Unknown,
            sent: 0,
        }
    }

    fn cwd(&self) -> Option<&str> {
        self.cwd.as_deref()
    }

    /// An item new or changed, which a turn's time is then said after.
    fn send_item(&mut self, item: Item) -> Result<()> {
        self.last_item = Some(item.id().to_string());
        self.send_line(&Ev::item(item))
    }

    /// A line, with small pictures for the pictures in it.
    fn send_line(&self, ev: &Ev) -> Result<()> {
        let line = serde_json::to_string(ev)?;
        self.out.raw(&super::thumb::fill_line(&line))?;
        Ok(())
    }

    fn state_now(&self) -> AgentState {
        if self.asks.iter().any(|waiting| waiting.held) || !self.asks.is_empty() {
            AgentState::Blocked
        } else if self.since.is_some() {
            AgentState::Working
        } else {
            AgentState::Idle
        }
    }

    fn tell_state(&mut self) -> Result<()> {
        let now = self.state_now();
        if self.state != Some(now) {
            self.state = Some(now);
            self.out.send(&Ev::State {
                state: now,
                since: if now == AgentState::Idle { None } else { self.since.or(Some(super::now())) },
            })?;
        }
        Ok(())
    }

    fn read_history(&mut self, last: usize, paging: bool) {
        self.asked = last;
        self.paging = paging;
        self.reading = Some(Instant::now());
        enqueue(&self.link, json!({ "op": "history", "last": last }));
    }

    fn binding(&self) -> Option<String> {
        self.session.as_ref().map(|session| {
            format!("claude:{session}:{}", self.model_ack.as_deref().unwrap_or_default())
        })
    }

    fn tell_binding(&self) -> Result<()> {
        if let (Some(session), Some(binding)) = (&self.session, self.binding()) {
            self.out.send(&Ev::ClaudeState { binding, session_key: format!("claude:{session}") })?;
        }
        Ok(())
    }

    fn queue_selection_or_send(&self, mut op: Value) {
        if let Some(session) = &self.session {
            op["session"] = json!(session);
        }
        if let Some(failure) = &self.model_ack {
            op["modelAck"] = json!(failure);
        }
        enqueue(&self.link, op);
    }

    /// The client's ask.
    fn op(&mut self, op: Op) -> Result<()> {
        if !self.hello {
            self.out.refused("Claude's chat is starting")?;
            return Ok(());
        }
        // Compare the phone's snapshot before creating a preview or exposing
        // text or paths to the plugin. Older phones have no binding field.
        let observed = match &op {
            Op::Send { binding, .. } | Op::SetModel { binding, .. } => binding.as_ref(),
            _ => None,
        };
        if observed.is_some() && observed != self.binding().as_ref() {
            let row = match op {
                Op::Send { client_id, .. } => client_id,
                _ => None,
            };
            self.out.send(&Ev::Refused {
                message: "The Claude session or model changed. Check it before trying again.".into(),
                item_id: Some(row.unwrap_or_default()),
            })?;
            return Ok(());
        }
        match op {
            // These two open a picker in the terminal when given nothing:
            // the model menu is the phone's own.
            Op::Send { text, attachments, client_id, .. } if attachments.is_empty() && matches!(text.trim(), "/model" | "/effort") => {
                self.out.send(&Ev::Refused {
                    message: "choose the model and how hard it thinks in the model menu".into(),
                    item_id: client_id,
                })?;
            }
            Op::Send { text, attachments, client_id, .. } => {
                let (pictures, files): (Vec<_>, Vec<_>) = attachments.into_iter().filter(|a| a.path.is_some()).partition(|a| a.image);
                let paths = |list: Vec<Attachment>| list.into_iter().filter_map(|a| a.path).collect::<Vec<_>>();
                let (pictures, files) = (paths(pictures), paths(files));
                // Older phones send a bare path. Give it a visible caption
                // before displaying or queuing it, just as newer phones do.
                let text = if text.trim().is_empty() && (!pictures.is_empty() || !files.is_empty()) {
                    "Attachments".to_string()
                } else {
                    text
                };
                // As the mod puts it to Claude: the paths after the words.
                let words: Vec<&str> = std::iter::once(text.as_str())
                    .chain(pictures.iter().map(String::as_str))
                    .chain(files.iter().map(String::as_str))
                    .filter(|part| !part.is_empty())
                    .collect();
                let words = words.join("\n");
                let may_be_command = pictures.is_empty() && files.is_empty() && crate::claude_command(&text).is_some();
                let client_id = client_id.filter(|id| id.starts_with("outgoing-") && id.len() <= 64);
                let mut send = json!({ "op": "send", "text": text, "pictures": pictures, "files": files });
                if may_be_command {
                    // A command can be rejected before it ever reaches the
                    // transcript. v15 reports its outcome using the phone ID.
                    if let Some(id) = client_id {
                        if self.version >= 15 {
                            send["itemId"] = json!(id);
                        } else {
                            // Older plugins have no command completion event.
                            self.out.send(&Ev::RemoveItems { ids: vec![id] })?;
                        }
                    }
                } else if !words.trim().is_empty() {
                    self.sent += 1;
                    let id = format!("sent-{}-{}", super::now(), self.sent);
                    if let Some(Said::Item(item @ Item::User { .. })) = said(&id, &words, 0, self.cwd()) {
                        // A tagged phone already shows the original until Claude takes it.
                        if client_id.is_none() {
                            self.send_item(item)?;
                        }
                        if self.version >= 12 {
                            send["itemId"] = json!(id);
                        }
                        self.waiting_words.push_back(Words {
                            id,
                            client_id,
                            receipt: Receipt::Pending,
                            said: words,
                            after: self.last_said.clone(),
                        });
                    }
                }
                self.queue_selection_or_send(send);
            }
            Op::Interrupt => enqueue(&self.link, json!({ "op": "interrupt" })),
            Op::SetModel { model, effort, .. } => {
                let current = self.models.as_ref().map(|(_, value, _)| value.clone());
                let model = (Some(&model) != current.as_ref() && !model.is_empty()).then_some(model);
                self.queue_selection_or_send(json!({ "op": "model", "model": model, "effort": effort }));
            }
            Op::Answer { ask, choice, answers, .. } => self.answer(&ask, choice, answers)?,
            Op::PickCodex { .. } => self.out.refused("no Codex conversation to choose")?,
            Op::Older => self.older()?,
            // Open is answered where ops are read (`read_ops`).
            Op::Install | Op::Reload | Op::Open { .. } => {}
            Op::Task { .. } => self.out.refused("Claude Code tells of no workflow runs here")?,
        }
        Ok(())
    }

    fn answer(&mut self, key: &str, choice: Choice, answers: Vec<String>) -> Result<()> {
        let Some(at) = self.asks.iter().position(|waiting| waiting.ask.id == key) else {
            self.out.refused("that was answered already")?;
            return Ok(());
        };
        if !self.asks[at].held {
            self.out.refused("answer it in the terminal")?;
            return Ok(());
        }
        let waiting = &self.asks[at];
        if !waiting.ask.choices.contains(&choice) {
            self.out.refused("that answer is not offered")?;
            return Ok(());
        }
        let said = match choice {
            Choice::Decline => json!({ "behavior": "deny", "message": "The person declined in the ThinkTerm app." }),
            Choice::AcceptForSession => json!({ "behavior": "allow", "session": true }),
            Choice::Accept if waiting.ask.kind == AskKind::Question => {
                if answers.len() != waiting.questions.len() || answers.iter().any(|a| a.trim().is_empty()) {
                    self.out.refused("answer every question")?;
                    return Ok(());
                }
                let named: serde_json::Map<String, Value> =
                    waiting.questions.iter().cloned().zip(answers.into_iter().map(Value::String)).collect();
                json!({ "behavior": "allow", "answers": named })
            }
            Choice::Accept => json!({ "behavior": "allow" }),
        };
        let mut shared = lock(&self.link);
        shared.answers.insert(key.to_string(), said);
        self.link.1.notify_all();
        Ok(())
    }

    fn older(&mut self) -> Result<()> {
        if !self.held.is_empty() {
            let (held, page) = split_history(std::mem::take(&mut self.held));
            self.held = held;
            return self.send_page(page, false);
        }
        // A page asked for and never come (too large to cross) is asked
        // for again, not waited on for good.
        let reading = self.reading.is_some_and(|at| at.elapsed() < HISTORY_WAIT);
        if self.more && !reading && self.asked < ROWS_MOST {
            self.read_history((self.asked * 4).min(ROWS_MOST), true);
            return Ok(());
        }
        self.out.send(&Ev::History {
            items: Vec::new(),
            more: false,
            reset: false,
        })?;
        Ok(())
    }

    fn send_page(&mut self, page: Vec<Item>, reset: bool) -> Result<()> {
        if let Some(first) = page.first() {
            self.oldest = Some(first.id().to_string());
        }
        let more = !self.held.is_empty() || (self.more && self.asked < ROWS_MOST);
        self.send_line(&Ev::History {
            items: page,
            more,
            reset,
        })
    }

    /// What the mod tells.
    fn event(&mut self, copy: &str, ev: &Value, target: &Target) -> Result<()> {
        let s = |key: &str| ev[key].as_str().unwrap_or_default();
        match s("t") {
            "hello" => {
                // The mod's first word, again after each reload of it.
                let session = ev["session"].as_str().map(str::to_owned);
                if self.session.is_some() && session != self.session {
                    self.waiting_words.clear();
                }
                self.session = session;
                self.model_ack = ev["modelFailure"].as_str().map(str::to_owned);
                self.tell_binding()?;
                self.hello = true;
                self.last_said = HistoryPosition::Unknown;
                self.copy = copy.to_string();
                self.version = ev["mod"].as_u64().unwrap_or(0) as u32;
                if let Some(cwd) = ev["cwd"].as_str().filter(|cwd| !cwd.is_empty()) {
                    self.cwd = Some(cwd.to_string());
                    self.place.set(cwd);
                }
                self.since = ev["working"].as_bool().unwrap_or(false).then(super::now);
                self.asks.clear();
                self.writing.clear();
                self.tools.clear();
                self.ended.clear();
                self.results.clear();
                self.shots.clear();
                self.state = None;
                self.out.send(&Ev::Hello {
                    protocol: PROTOCOL,
                    agent: "claude".into(),
                    // The session's own name (`/rename`), when the mod knows it.
                    title: title_of(&ev["title"]),
                    guessed: false,
                })?;
                if self.version < version_in_folder(target) {
                    self.out.send(&Ev::Outdated)?;
                }
                if let Some(mode) = ev["mode"].as_str().filter(|m| !m.is_empty()) {
                    self.out.send(&Ev::Mode { mode: mode.to_string() })?;
                }
                self.read_history(ROWS_FIRST, false);
                self.tell_state()?;
            }
            "rows" => self.rows(ev)?,
            "reset" => {
                self.waiting_words.clear();
                self.session = ev["session"].as_str().map(str::to_owned);
                self.model_ack = None;
                self.tell_binding()?;
                self.held.clear();
                self.asks.clear();
                self.last_said = HistoryPosition::Unknown;
                self.tools.clear();
                self.ended.clear();
                self.results.clear();
                self.shots.clear();
                self.writing.clear();
                self.since = None;
                self.out.send(&Ev::History {
                    items: Vec::new(),
                    more: false,
                    reset: true,
                })?;
                self.read_history(ROWS_FIRST, false);
                self.tell_state()?;
            }
            "row" => self.row(ev)?,
            "chunk" => self.chunk(ev)?,
            "step" => {
                let key_turn = s("turn").to_string();
                let step = ev["step"].as_u64().unwrap_or(0);
                for (key, writing) in self.writing.iter_mut() {
                    if key.0 == key_turn && key.1 == step {
                        writing.sent = None;
                    }
                }
                self.write_on()?;
            }
            "turn" => self.turn(ev)?,
            "done" => self.done(ev)?,
            "ask" => self.ask(ev)?,
            "resolved" => {
                let key = s("key");
                if let Some(at) = self.asks.iter().position(|waiting| waiting.ask.id == key) {
                    self.asks.remove(at);
                    self.out.send(&Ev::Resolved { id: key.to_string() })?;
                }
                // A hook of the mod's still holding it lets go now.
                let mut shared = lock(&self.link);
                shared.answers.remove(key);
                shared.gone.insert(key.to_string());
                self.link.1.notify_all();
                drop(shared);
                self.tell_state()?;
            }
            "commands" => {
                let commands = ev["commands"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| {
                        let name = c["name"].as_str()?;
                        (!TERMINAL_COMMANDS.contains(&name) && !name.starts_with("__")).then(|| CommandInfo {
                            name: format!("/{name}"),
                            description: head(c["description"].as_str().unwrap_or_default(), DETAIL_KEPT),
                            args: None,
                            kind: Some(CommandKind::Command),
                        })
                    })
                    .collect();
                self.out.send(&Ev::Commands { commands })?;
            }
            "models" => self.models(ev)?,
            "usage" => {
                self.out.send(&Ev::Context { context: context_of(ev) })?;
            }
            "compacted" => {
                self.compactions += 1;
                let id = format!("compacted-{}-{}", super::now(), self.compactions);
                self.send_item(Item::Note {
                    id,
                    note: NoteKind::Compacted,
                    text: String::new(),
                })?;
            }
            "commandDone" if s("itemId").starts_with("outgoing-") => {
                self.out.send(&Ev::RemoveItems { ids: vec![s("itemId").to_string()] })?;
            }
            "submitted" => {
                let pending = &mut self.waiting_words;
                let Some(at) = pending.iter().position(|w| w.id == s("itemId")) else { return Ok(()) };
                if pending[at].receipt != Receipt::Echoed {
                    pending[at].receipt = Receipt::Accepted;
                    let Some(early) = pending.iter().position(|w| {
                        w.receipt == Receipt::Echoed && w.said.trim() == pending[at].said.trim()
                    }) else { return Ok(()) };
                    pending[early].receipt = Receipt::Pending;
                }
                let words = pending.remove(at).expect("matched submission");
                let id = words.client_id.unwrap_or(words.id);
                if let Some(item) = said(&id, &words.said, 0, self.cwd()) {
                    self.said_item(item)?;
                }
            }
            "modelFailure" | "refused" => {
                if s("t") == "modelFailure" {
                    self.model_ack = ev["modelFailure"].as_str().map(str::to_owned);
                    return self.tell_binding();
                }
                // Something said here that Claude did not take: not shown
                // again as waiting.
                let mut item_id = String::new();
                if ev["dropped"].as_bool() == Some(true) {
                    let at = match (ev["itemId"].as_str(), ev["words"].as_str()) {
                        (Some(id), ..) if id.starts_with("outgoing-") => {
                            item_id = id.to_string();
                            None
                        }
                        (Some(id), ..) => {
                            // A reset may have retired the send while Claude
                            // was deciding. Its error belongs to the old chat.
                            let Some(at) = self.waiting_words.iter().position(|words| words.id == id) else {
                                return Ok(());
                            };
                            Some(at)
                        }
                        (None, Some(words)) => self.waiting(words, ev["cutUnits"].as_u64()),
                        // A mod that does not say which: they go in order.
                        (None, None) => Some(0),
                    };
                    if let Some(words) = at.and_then(|at| self.waiting_words.remove(at)) {
                        if words.receipt == Receipt::Echoed {
                            // This echo belongs to a different copy of the same prompt.
                            if let Some(other) = self.waiting_words.iter_mut().find(|w| {
                                w.client_id.is_some() && w.receipt == Receipt::Pending && w.said.trim() == words.said.trim()
                            }) {
                                other.receipt = Receipt::Echoed;
                            }
                        }
                        item_id = words.client_id.unwrap_or(words.id);
                    }
                }
                self.out.send(&Ev::Refused {
                    message: s("message").to_owned(),
                    item_id: Some(item_id),
                })?;
                if let Some(failure) = ev["modelFailure"].as_str() {
                    self.model_ack = Some(failure.to_owned());
                    self.tell_binding()?;
                }
            }
            "mode" if !s("mode").is_empty() => self.out.send(&Ev::Mode { mode: s("mode").to_string() })?,
            // Renamed, or a session taken up with a name of its own (or none).
            "title" => self.out.send(&Ev::Title { title: title_of(&ev["title"]) })?,
            // What this side does not know yet.
            _ => {}
        }
        Ok(())
    }

    fn rows(&mut self, ev: &Value) -> Result<()> {
        if let (Some(active), Some(source)) = (self.session.as_deref(), ev["session"].as_str()) {
            if active != source {
                return Ok(());
            }
        }
        self.reading = None;
        let rows = ev["rows"].as_array().cloned().unwrap_or_default();
        let asked = ev["asked"].as_u64().unwrap_or(self.asked as u64) as usize;
        self.asked = asked;
        self.more = rows.len() >= asked && asked < ROWS_MOST;
        if ev["rows"].is_array() && asked > 0 {
            let ids = self.found_kept(&rows);
            if !ids.is_empty() {
                self.out.send(&Ev::RemoveItems { ids })?;
            }
        }
        let items = history_items(&rows, self.cwd());
        if self.paging {
            self.paging = false;
            // What is older than what the client holds.
            let older = match self.oldest.as_deref().and_then(|oldest| items.iter().position(|i| i.id() == oldest)) {
                Some(at) => items.into_iter().take(at).collect(),
                None => Vec::new(),
            };
            if older.is_empty() {
                self.more = false;
            }
            let (held, page) = split_history(older);
            self.held = held;
            return self.send_page(page, false);
        }
        let (held, page) = split_history(items);
        self.held = held;
        self.last_item = page.last().map(|item| item.id().to_string());
        self.send_page(page, true)?;
        // History from the start drops what a client shows as asked: what
        // still waits is said again after it.
        for waiting in &self.asks {
            self.out.send(&Ev::Ask { ask: waiting.ask.clone() })?;
        }
        // And what was said here that Claude has not taken yet.
        let waiting: Vec<Item> = self
            .waiting_words
            .iter()
            .filter(|words| words.client_id.is_none())
            .filter_map(|words| match said(&words.id, &words.said, 0, self.cwd()) {
                Some(Said::Item(item)) => Some(item),
                _ => None,
            })
            .collect();
        for item in waiting {
            self.send_item(item)?;
        }
        Ok(())
    }

    /// Which of the things that wait `text`, a row's, is.
    fn waiting(&self, text: &str, cut_units: Option<u64>) -> Option<usize> {
        let mut matches = self.waiting_words
            .iter()
            .enumerate()
            .filter(|(_, words)| same_words(&words.said, text, cut_units));
        let (at, first) = matches.next()?;
        // A shared prefix cannot identify different endings. Identical
        // originals can still be told apart by the plugin's receipt.
        if cut_units.is_some() && matches.any(|(_, w)| {
            self.version < 16 || first.client_id.is_none() || w.client_id.is_none() || w.said != first.said
        }) {
            return None;
        }
        Some(at)
    }

    fn take_echo(&mut self, at: usize) -> Option<Words> {
        let pending = &mut self.waiting_words;
        if pending[at].client_id.is_none() {
            return pending.drain(..=at).last();
        }
        if self.version >= 16 {
            let text = pending[at].said.trim();
            let mut same = pending.iter().enumerate()
                .filter(|(_, w)| w.client_id.is_some() && w.said.trim() == text);
            if same.clone().nth(1).is_some() {
                if let Some((i, _)) = same.clone().find(|(_, w)| w.receipt == Receipt::Accepted) {
                    return pending.remove(i);
                }
                // The phone already shows both originals. Don't create a third row.
                if let Some((i, _)) = same.find(|(_, w)| w.receipt == Receipt::Pending) {
                    pending[i].receipt = Receipt::Echoed;
                }
                return None;
            }
        }
        pending.remove(at)
    }

    /// Lets go of what waits no more, going by the session's `rows`: they
    /// hold what was taken while no link told of it.
    fn found_kept(&mut self, rows: &[Value]) -> Vec<String> {
        let mut confirmed = Vec::new();
        let said: Vec<_> = rows
            .iter()
            .filter(|row| row["role"] == "user")
            .filter_map(|row| {
                let uuid = row["uuid"].as_str()?;
                let text = row["text"].as_str()?;
                let cut = row["cutUnits"].as_u64();
                let matched = cut.and_then(|_| self.waiting(text, cut))
                    .map(|at| self.waiting_words[at].id.clone());
                Some((uuid, text, cut, matched))
            })
            .filter(|(uuid, text, ..)| !uuid.is_empty() && !text.trim().is_empty())
            .collect();
        let mut from = 0;
        self.waiting_words.retain_mut(|words| {
            let start = match &words.after {
                HistoryPosition::Unknown => return true,
                HistoryPosition::Empty => from,
                HistoryPosition::After(anchor) => {
                    let Some(at) = said.iter().position(|(uuid, ..)| *uuid == anchor) else {
                        // This page doesn't reach back to the submission.
                        return true;
                    };
                    from.max(at + 1)
                }
            };
            let kept = said[start..].iter().position(|(_, text, cut, matched)| {
                match cut {
                    None => same_words(&words.said, text, None),
                    Some(_) => matched.as_ref() == Some(&words.id),
                }
            });
            if let Some(at) = kept {
                if let Some(id) = words.client_id.take() {
                    confirmed.push(id);
                }
                from = start + at + 1;
                false
            } else {
                // Keep the lower bound across snapshots. A reconnect can
                // replay the same UUID before the next prompt is taken.
                if from > 0 && from == start {
                    words.after = HistoryPosition::After(said[from - 1].0.to_string());
                }
                true
            }
        });
        if let Some((uuid, ..)) = said.last() {
            self.last_said = HistoryPosition::After(uuid.to_string());
        } else if rows.is_empty() && !self.paging {
            self.last_said = HistoryPosition::Empty;
        }
        confirmed
    }

    /// A row the session kept, as it was kept.
    fn row(&mut self, ev: &Value) -> Result<()> {
        let uuid = ev["uuid"].as_str().unwrap_or_default().to_string();
        // A row's content is its blocks, or for a plain prompt one string.
        let content = match &ev["content"] {
            Value::Array(blocks) => blocks.clone(),
            Value::String(text) => vec![json!({ "type": "text", "text": text })],
            _ => Vec::new(),
        };
        if ev["meta"].as_bool() == Some(true) || uuid.is_empty() {
            return Ok(());
        }
        match ev["door"].as_str().unwrap_or_default() {
            "prompt" | "command" => {
                let text = texts(&content);
                let pictures = content.iter().filter(|b| b["type"] == "image").count();
                // A phone keeps its own pending rows until their individual
                // outcomes arrive. A later echo cannot confirm an earlier row.
                let ours = ev["door"] == "prompt" && ev["ours"].as_bool() == Some(true);
                let taken = ours
                    .then(|| self.waiting(&text, ev["cutUnits"].as_u64()))
                    .flatten()
                    .filter(|&at| {
                        !matches!(&self.waiting_words[at].after, HistoryPosition::After(id) if id == &uuid)
                    });
                self.last_said = HistoryPosition::After(uuid.clone());
                let (id, text) = if let Some(at) = taken {
                    let words = self.take_echo(at);
                    // A replay of this row cannot confirm another send.
                    for waiting in &mut self.waiting_words {
                        waiting.after = self.last_said.clone();
                    }
                    let Some(words) = words else { return Ok(()) };
                    (words.client_id.unwrap_or(words.id), words.said)
                } else {
                    (uuid, text)
                };
                if let Some(item) = said(&id, &text, pictures, self.cwd()) {
                    self.said_item(item)?;
                }
            }
            "tool-result" => {
                // The pictures in the results, which the row's content no
                // longer holds: told beside it, by call.
                // A picture file read is kept as Claude saw it too: the file
                // may be written over (a screenshot taken again under its
                // name), and each row shows what was seen then.
                for told in ev["pictures"].as_array().into_iter().flatten() {
                    if let Some(id) = told["id"].as_str() {
                        let pictures = super::thumb::pictures_in(&told["images"]);
                        if !pictures.is_empty() {
                            self.shots.insert(id.to_string(), pictures);
                        }
                    }
                }
                for block in content.iter().filter(|b| b["type"] == "tool_result") {
                    let Some(id) = block["tool_use_id"].as_str() else {
                        continue;
                    };
                    let text = match &block["content"] {
                        Value::String(text) => text.clone(),
                        Value::Array(parts) => texts(parts),
                        _ => String::new(),
                    };
                    let error = block["is_error"].as_bool().unwrap_or(false);
                    self.ended.insert(id.to_string(), (text, error));
                    self.tool_ended(id)?;
                }
            }
            "notice" if ev["name"] == "compact_boundary" => {}
            "notice" if ev["name"] == "local_command" => {
                if let Some(item) = said(&uuid, &texts(&content), 0, self.cwd()) {
                    self.said_item(item)?;
                }
            }
            "response" => {
                for block in &content {
                    match block["type"].as_str().unwrap_or_default() {
                        "text" => {
                            let id = self.block_id("text", &uuid);
                            self.written(id, false, block["text"].as_str().unwrap_or_default())?;
                        }
                        "thinking" => {
                            let id = self.block_id("thinking", &uuid);
                            self.written(id, true, block["thinking"].as_str().unwrap_or_default())?;
                        }
                        "tool_use" => {
                            self.block_id("tool", &uuid);
                            if let (Some(id), Some(name)) = (block["id"].as_str(), block["name"].as_str()) {
                                self.tool_started(id, name, block["input"].clone())?;
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// An item of what was said: a command's output goes with the command
    /// before it.
    fn said_item(&mut self, item: Said) -> Result<()> {
        match item {
            Said::Item(item) => self.send_item(item),
            Said::Output(id, output) => self.send_item(Item::Text { id, text: output }),
        }
    }

    /// The id a kept block of the step goes by: the one its words were
    /// written under as they came, else the row's own.
    fn block_id(&mut self, kind: &'static str, uuid: &str) -> String {
        while let Some((index, came)) = self.blocks.pop_front() {
            if came != kind {
                continue;
            }
            if let Some((turn, step)) = &self.step {
                let key = (turn.clone(), *step, index);
                if let Some(writing) = self.writing.get(&key) {
                    return writing.id.clone();
                }
            }
            break;
        }
        uuid.to_string()
    }

    /// Words written whole: the ones as they came are done with.
    fn written(&mut self, id: String, thinking: bool, text: &str) -> Result<()> {
        self.writing.retain(|_, writing| writing.id != id);
        if text.trim().is_empty() {
            return Ok(());
        }
        let text = head(text, TEXT_KEPT);
        self.send_item(if thinking { Item::Thinking { id, text } } else { Item::Text { id, text } })
    }

    fn chunk(&mut self, ev: &Value) -> Result<()> {
        let turn = ev["turn"].as_str().unwrap_or_default().to_string();
        let step = ev["step"].as_u64().unwrap_or(0);
        let index = ev["index"].as_u64().unwrap_or(0);
        if self.step.as_ref() != Some(&(turn.clone(), step)) {
            self.step = Some((turn.clone(), step));
            self.blocks.clear();
        }
        let kind: &'static str = match ev["kind"].as_str() {
            Some("text") => "text",
            Some("thinking") => "thinking",
            Some("tool") => "tool",
            _ => return Ok(()),
        };
        if !self.blocks.iter().any(|(i, _)| *i == index) {
            self.blocks.push_back((index, kind));
        }
        if kind == "tool" {
            return Ok(());
        }
        let key = (turn.clone(), step, index);
        let writing = self.writing.entry(key).or_insert_with(|| Writing {
            id: format!("w-{turn}-{step}-{index}"),
            thinking: kind == "thinking",
            text: String::new(),
            sent: None,
        });
        writing.text.push_str(ev["text"].as_str().unwrap_or_default());
        Ok(())
    }

    /// Words still being written, sent as far as they go, every so often.
    fn write_on(&mut self) -> Result<()> {
        let mut due = Vec::new();
        for writing in self.writing.values_mut() {
            if writing.text.trim().is_empty() || writing.sent.is_some_and(|at| at.elapsed() < WRITING_EVERY) {
                continue;
            }
            writing.sent = Some(Instant::now());
            let text = head(&writing.text, TEXT_KEPT);
            let id = writing.id.clone();
            due.push(if writing.thinking { Item::Thinking { id, text } } else { Item::Text { id, text } });
        }
        for item in due {
            self.last_item = Some(item.id().to_string());
            self.out.send(&Ev::partial(item))?;
        }
        Ok(())
    }

    fn turn(&mut self, ev: &Value) -> Result<()> {
        let turn = ev["turn"].as_str().unwrap_or_default().to_string();
        if ev["phase"] == "start" {
            self.since = Some(super::now());
            return self.tell_state();
        }
        // Words that never came whole (the turn was stopped) are left as
        // far as they went.
        let left: Vec<Writing> = self.writing.drain().map(|(_, writing)| writing).collect();
        for writing in left {
            if !writing.text.trim().is_empty() {
                let text = head(&writing.text, TEXT_KEPT);
                let id = writing.id;
                self.send_item(if writing.thinking { Item::Thinking { id, text } } else { Item::Text { id, text } })?;
            }
        }
        self.blocks.clear();
        self.step = None;
        // What came of the turn's calls is all in: their ends are let go.
        self.tools.clear();
        self.ended.clear();
        self.results.clear();
        self.shots.clear();
        if ev["aborted"].as_bool() == Some(true) {
            self.send_item(Item::Note {
                id: format!("interrupted-{turn}"),
                note: NoteKind::Interrupted,
                text: String::new(),
            })?;
        }
        let ms = ev["ms"].as_u64().unwrap_or(0);
        if let Some(after) = self.last_item.clone().filter(|_| ms >= 1000) {
            self.out.send(&Ev::Worked {
                id: format!("worked-{turn}"),
                after,
                seconds: ms / 1000,
                speed: None,
            })?;
        }
        self.since = None;
        self.tell_state()
    }

    /// A call the model asked for, about to be decided and run.
    fn tool_started(&mut self, id: &str, name: &str, input: Value) -> Result<()> {
        let item = tool_item(id, name, &input, None, self.cwd());
        self.tools.insert(id.to_string(), (name.to_string(), input));
        self.send_item(item)
    }

    /// What the tool kept of a call (its output, a change's patch), told
    /// before or after the row of its result.
    fn done(&mut self, ev: &Value) -> Result<()> {
        let Some(id) = ev["id"].as_str() else {
            return Ok(());
        };
        let mut result = ev["result"].clone();
        if ev["interrupted"].as_bool() == Some(true) {
            result = json!({ "interrupted": true });
        }
        self.results.insert(id.to_string(), (result, ev["failed"].as_str().map(str::to_string)));
        if self.ended.contains_key(id) {
            self.tool_ended(id)?;
        }
        Ok(())
    }

    /// A call's item once it ended: its result's row, with what the tool kept.
    fn tool_ended(&mut self, id: &str) -> Result<()> {
        let Some((name, input)) = self.tools.get(id).cloned() else {
            return Ok(());
        };
        let (text, error) = self.ended.get(id).cloned().unwrap_or_default();
        let (result, failed) = self.results.get(id).cloned().unwrap_or((Value::Null, None));
        let end = End {
            result: &result,
            text: if text.is_empty() { failed.as_deref().unwrap_or_default() } else { &text },
            error: error || failed.is_some(),
            deny: None,
        };
        let mut item = tool_item(id, &name, &input, Some(&end), self.cwd());
        // The pictures a call gave back, as Claude saw them: over the file
        // a picture read names, which may hold another since.
        if let (Item::Command { pictures, .. } | Item::Tool { pictures, .. }, Some(shots)) = (&mut item, self.shots.get(id)) {
            pictures.clone_from(shots);
        }
        // Whole: nothing more comes for it.
        if self.ended.contains_key(id) && self.results.contains_key(id) {
            self.tools.remove(id);
            self.ended.remove(id);
            self.results.remove(id);
            self.shots.remove(id);
        }
        self.send_item(item)
    }

    fn ask(&mut self, ev: &Value) -> Result<()> {
        let key = ev["key"].as_str().unwrap_or_default().to_string();
        if key.is_empty() {
            return Ok(());
        }
        let held = ev["held"].as_bool().unwrap_or(false);
        let tool = ev["tool"].as_str().unwrap_or_default();
        let input = &ev["input"];
        let (kind, body, questions) = match tool {
            "AskUserQuestion" => (
                AskKind::Question,
                String::new(),
                questions(&input["questions"]),
            ),
            "Bash" | "PowerShell" => (
                AskKind::Command,
                input["command"].as_str().unwrap_or_default().to_string(),
                Vec::new(),
            ),
            "Edit" | "MultiEdit" | "Write" => {
                let path = input["file_path"].as_str().unwrap_or_default();
                let mut body = shown(path.to_string(), self.cwd());
                // Made wherever the text is: a change does not show that.
                let all = |edit: &Value| edit["replace_all"] == true;
                if all(input) || input["edits"].as_array().is_some_and(|e| e.iter().any(all)) {
                    body.push_str("\nreplace_all: true");
                }
                if tool == "Write" {
                    body.push_str(said_of_write(path, self.cwd().map(Path::new)));
                }
                // The change is in the chat over it, but for a call of a
                // subagent's, which is told only here.
                if !self.tools.contains_key(&key) {
                    for file in edited_files(tool, input, None, self.cwd()) {
                        body.push('\n');
                        body.push_str(&file.diff);
                    }
                }
                (AskKind::Edit, body, Vec::new())
            }
            _ => (
                AskKind::Tool,
                all_given(&tool_name(tool), input),
                Vec::new(),
            ),
        };
        // Cut, here or as the mod told it, it says so.
        let mut body = cut(&body, ASK_KEPT);
        if ev["cut"].as_bool() == Some(true) && !body.ends_with('…') {
            body.push_str(if body.is_empty() { "…" } else { "\n…" });
        }
        // A yes for the session is offered where it is told what it lets
        // pass, which is more than what is asked (`git push *`, or any edit).
        let remembered = match (held, kind) {
            (false, _) | (_, AskKind::Question) => None,
            _ => remembered(&ev["remembers"]),
        };
        let choices = match (held, &remembered) {
            (false, _) => Vec::new(),
            (true, Some(_)) => vec![Choice::Accept, Choice::AcceptForSession, Choice::Decline],
            (true, None) => vec![Choice::Accept, Choice::Decline],
        };
        // In Claude's own word for it, as the command does not say it.
        let unboxed = (input[UNBOXED] == true).then(|| UNBOXED.to_string());
        let reason: Vec<String> = unboxed.into_iter().chain(remembered).collect();
        let asked: Vec<String> = questions.iter().map(|q| q.question.clone()).collect();
        let ask = Ask {
            id: key.clone(),
            kind,
            network_access: false,
            cancel_turn: false,
            body,
            reason: (!reason.is_empty()).then(|| reason.join("\n")),
            // Where a command would run; a question is asked of no folder.
            cwd: (kind != AskKind::Question).then(|| self.cwd.clone()).flatten(),
            choices,
            questions,
        };
        self.asks.retain(|waiting| waiting.ask.id != key);
        self.asks.push(Waiting {
            ask: ask.clone(),
            questions: asked,
            held,
        });
        self.out.send(&Ev::Ask { ask })?;
        self.tell_state()
    }

    fn models(&mut self, ev: &Value) -> Result<()> {
        let options: Vec<String> = ev["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| o.as_str().map(str::to_string))
            .collect();
        let using = ev["model"].as_str().unwrap_or_default().to_string();
        let value = ev["value"].as_str().unwrap_or_default().to_string();
        if let Some(effort) = ev["effort"].as_str().filter(|e| !e.is_empty()) {
            self.effort = Some(effort.to_string());
        }
        // The row reads "Default (recommended)" until a model is picked.
        let current = if options.contains(&value) { value } else { "default".to_string() };
        let models = options
            .iter()
            .map(|id| ModelChoice {
                id: id.clone(),
                name: model_name(id, (id == &current).then_some(using.as_str())),
                efforts: if id.starts_with("haiku") { Vec::new() } else { EFFORTS.iter().map(|e| e.to_string()).collect() },
                description: String::new(),
            })
            .collect();
        self.models = Some((options, current.clone(), using));
        self.out.send(&Ev::Models {
            current: Some(current),
            effort: self.effort.clone(),
            models,
        })?;
        Ok(())
    }
}

/// How full the context is, from the mod's `usage`: what the last answer
/// took of the window, what fills it as `/context` breaks it down, where
/// Claude compacts by itself, and what the session cost.
fn context_of(ev: &Value) -> ContextInfo {
    let used = ev["tokens"].as_u64();
    let mut counted: HashMap<PartKind, u64> = HashMap::new();
    for category in ev["parts"].as_array().into_iter().flatten() {
        // Free space and the compaction buffer are not in it, and the
        // tools loaded on demand are not counted till they load.
        if category["kind"].as_str() != Some("used") {
            continue;
        }
        let tokens = category["tokens"].as_u64().unwrap_or(0);
        if tokens > 0 {
            *counted.entry(part_of(category["name"].as_str().unwrap_or_default())).or_default() += tokens;
        }
    }
    // Estimated, but adding up to what the model said it took.
    let sum: u64 = counted.values().sum();
    let scale = match used {
        Some(used) if sum > 0 => used as f64 / sum as f64,
        _ => 1.0,
    };
    let mut parts: Vec<ContextPart> = counted
        .into_iter()
        .map(|(kind, tokens)| ContextPart {
            kind,
            tokens: (tokens as f64 * scale).round() as u64,
        })
        .filter(|part| part.tokens > 0)
        .collect();
    parts.sort_by_key(|part| (std::cmp::Reverse(part.tokens), part_order(part.kind)));
    ContextInfo {
        used,
        window: ev["window"].as_u64().filter(|&window| window > 0),
        parts,
        compacts_at: ev["compacts_at"].as_u64().filter(|&at| at > 0),
        totals: crate::Usage {
            cost: ev["cost"].as_f64().filter(|cost| cost.is_finite() && *cost > 0.0),
            ..Default::default()
        },
        limits: ev["limits"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|limit| {
                let kind = limit["kind"].as_str().filter(|kind| !kind.is_empty())?;
                let percent = limit["percent"].as_f64().filter(|p| p.is_finite())?;
                Some(UsageLimit {
                    kind: kind.to_string(),
                    percent: percent.clamp(0.0, 100.0),
                    resets_at: limit["resets"].as_str().and_then(unix_of),
                })
            })
            .collect(),
    }
}

/// An ISO 8601 time (`2026-11-27T17:00:00Z`, `2026-11-27T17:00:00.5+08:00`)
/// in unix seconds.
fn unix_of(text: &str) -> Option<u64> {
    let (date, time) = text.split_once(['T', ' '])?;
    let mut ymd = date.splitn(3, '-').map(|part| part.parse::<i64>().ok());
    let (year, month, day) = (ymd.next()??, ymd.next()??, ymd.next()??);
    // The zone: Z, or an offset after the clock time.
    let (clock, offset) = if let Some(clock) = time.strip_suffix(['Z', 'z']) {
        (clock, 0)
    } else {
        let at = time.rfind(['+', '-'])?;
        let (clock, zone) = time.split_at(at);
        let sign = if zone.starts_with('-') { -1 } else { 1 };
        let (hours, minutes) = zone[1..].split_once(':').unwrap_or((&zone[1..zone.len().min(3)], &zone[zone.len().min(3)..]));
        (clock, sign * (hours.parse::<i64>().ok()? * 3600 + minutes.parse::<i64>().unwrap_or(0) * 60))
    };
    let mut hms = clock.split(':');
    let (hour, minute) = (hms.next()?.parse::<i64>().ok()?, hms.next()?.parse::<i64>().ok()?);
    let second = hms.next().map_or(Some(0.0), |s| s.parse::<f64>().ok())? as i64;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    // Days from 1970-01-01 to the date (the civil calendar, by eras).
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let of_era = y - era * 400;
    let of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let of_cycle = of_era * 365 + of_era / 4 - of_era / 100 + of_year;
    let days = era * 146_097 + of_cycle - 719_468;
    u64::try_from(days * 86_400 + hour * 3600 + minute * 60 + second - offset).ok()
}

/// What a row of `/context` is.
fn part_of(name: &str) -> PartKind {
    match name {
        "System prompt" => PartKind::System,
        "Memory files" => PartKind::Instructions,
        "Messages" => PartKind::Messages,
        "System tools" | "MCP tools" | "Custom agents" | "Skills" | "Slash commands" => PartKind::Tools,
        _ => PartKind::Other,
    }
}

/// Parts the same size come in one order.
fn part_order(kind: PartKind) -> u8 {
    match kind {
        PartKind::System => 0,
        PartKind::Tools => 1,
        PartKind::Instructions => 2,
        PartKind::Messages => 3,
        _ => 4,
    }
}

/// A model of Claude Code's model row, as people know it: the one in use
/// says which it is when it is the default.
fn model_name(id: &str, using: Option<&str>) -> String {
    let (base, long) = match id.strip_suffix("[1m]") {
        Some(base) => (base, true),
        None => (id, false),
    };
    let mut name = match base {
        "default" => "Default".to_string(),
        "opusplan" => "Opus Plan".to_string(),
        other => {
            let mut chars = other.chars();
            chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default()
        }
    };
    if long {
        name.push_str(" (1M)");
    }
    if base == "default" {
        if let Some(model) = using.filter(|m| !m.is_empty()) {
            name = format!("{name} ({})", pretty_model(model));
        }
    }
    name
}

/// `claude-opus-5-5` as "Opus 5.5".
fn pretty_model(model: &str) -> String {
    let rest = model.strip_prefix("claude-").unwrap_or(model);
    let mut words = rest.split('-');
    let Some(family) = words.next() else {
        return model.to_string();
    };
    let numbers: Vec<&str> = words.take_while(|w| w.chars().all(|c| c.is_ascii_digit()) && w.len() <= 2).collect();
    let mut chars = family.chars();
    let family: String = chars.next().map(|first| first.to_uppercase().chain(chars).collect()).unwrap_or_default();
    if numbers.is_empty() {
        family
    } else {
        format!("{family} {}", numbers.join("."))
    }
}

/// What has a command run outside of Claude's sandbox, among what its shells
/// are given.
const UNBOXED: &str = "dangerouslyDisableSandbox";

/// What a yes for the session lets pass from then on, as Claude's prompt
/// offers it, in the words of its settings and its terminal. None where it
/// offers nothing, or more than is read over the answers.
fn remembered(updates: &Value) -> Option<String> {
    let mut lines = Vec::new();
    for update in updates.as_array()? {
        let each = |key: &str| update[key].as_array().into_iter().flatten();
        match update["type"].as_str().unwrap_or_default() {
            "addRules" if update["behavior"] == "allow" => {
                lines.extend(each("rules").map(|rule| {
                    let tool = rule["toolName"].as_str().unwrap_or_default();
                    match rule["ruleContent"].as_str() {
                        Some(which) => format!("{tool}({which})"),
                        None => tool.to_string(),
                    }
                }))
            }
            "addDirectories" => lines.extend(
                each("directories").map(|dir| format!("access to {}", dir.as_str().unwrap_or("…"))),
            ),
            "setMode" if update["mode"] == "acceptEdits" => lines.push(
                "accept edits (auto-approve file edits and common file commands)".to_string(),
            ),
            // One not known here is told as it is.
            _ => lines.push(update.to_string()),
        }
    }
    let said = format!("for this session:\n{}", lines.join("\n"));
    (!lines.is_empty() && said.len() <= REMEMBERED_KEPT).then_some(said)
}

/// A tool's name as the chat shows it: an MCP tool's as its server's.
pub(super) fn tool_name(tool: &str) -> String {
    match tool.strip_prefix("mcp__").and_then(|rest| rest.split_once("__")) {
        Some((server, name)) => format!("{server} {name}"),
        None => tool.to_string(),
    }
}

fn questions(asked: &Value) -> Vec<Question> {
    asked
        .as_array()
        .into_iter()
        .flatten()
        .map(|q| Question {
            question: q["question"].as_str().unwrap_or_default().to_string(),
            header: q["header"].as_str().unwrap_or_default().to_string(),
            options: q["options"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|o| QuestionOption {
                    label: o["label"].as_str().unwrap_or_default().to_string(),
                    description: o["description"].as_str().unwrap_or_default().to_string(),
                })
                .collect(),
            multi: q["multiSelect"].as_bool().unwrap_or(false),
        })
        .collect()
}

/// The text blocks of a row, joined.
fn texts(content: &[Value]) -> String {
    content
        .iter()
        .filter(|b| b["type"] == "text")
        .filter_map(|b| b["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// What a row of what was said becomes.
enum Said {
    Item(Item),
    /// A command's output, shown as said back.
    Output(String, String),
}

/// The text between `<tag>` and `</tag>`, if `text` holds the tag.
fn tagged<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close).map_or(text.len(), |at| start + at);
    Some(&text[start..end])
}

/// Escape sequences taken out of a command's output.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// A row of what was said (a prompt, a command typed and what it printed)
/// as an item: none for what the person never saw as said.
fn said(id: &str, text: &str, pictures: usize, cwd: Option<&str>) -> Option<Said> {
    let _ = cwd;
    let trimmed = text.trim();
    let id = id.to_string();
    if trimmed.is_empty() && pictures == 0 {
        return None;
    }
    for hidden in ["<system-reminder>", "<local-command-caveat>", "<task-notification>", "<command-message>"] {
        if trimmed.starts_with(hidden) {
            return None;
        }
    }
    if let Some(name) = tagged(trimmed, "command-name") {
        let args = tagged(trimmed, "command-args").unwrap_or_default().trim();
        let name = name.trim();
        let name = if name.starts_with('/') { name.to_string() } else { format!("/{name}") };
        let text = if args.is_empty() { name } else { format!("{name} {args}") };
        return Some(Said::Item(Item::User {
            id,
            text,
            attachments: Vec::new(),
        }));
    }
    for tag in ["local-command-stdout", "local-command-stderr", "bash-stdout"] {
        if trimmed.starts_with(&format!("<{tag}>")) {
            let output = plain(tagged(trimmed, tag).unwrap_or_default()).trim().to_string();
            return (!output.is_empty()).then(|| Said::Output(id, tail(&output, OUTPUT_KEPT)));
        }
    }
    if let Some(command) = tagged(trimmed, "bash-input").filter(|_| trimmed.starts_with("<bash-input>")) {
        return Some(Said::Item(Item::Command {
            id,
            command: head(command.trim(), TEXT_KEPT),
            status: Status::Done,
            output: String::new(),
            exit: None,
            looks: Vec::new(),
            pictures: Vec::new(),
        }));
    }
    if trimmed.starts_with("[Request interrupted by user") {
        return Some(Said::Item(Item::Note {
            id,
            note: NoteKind::Interrupted,
            text: String::new(),
        }));
    }
    if trimmed.starts_with("This session is being continued from a previous conversation") {
        return Some(Said::Item(Item::Note {
            id,
            note: NoteKind::Compacted,
            text: String::new(),
        }));
    }
    let (words, mut attachments) = uploads(trimmed);
    for _ in 0..pictures {
        attachments.push(Attachment {
            name: "image".into(),
            image: true,
            path: None,
            thumb: None,
        });
    }
    Some(Said::Item(Item::User {
        id,
        text: head(&words, TEXT_KEPT),
        attachments,
    }))
}

/// What was said, and the files it ends with: the paths of files sent from
/// the phone, a line each, as Claude was told them.
fn uploads(text: &str) -> (String, Vec<Attachment>) {
    let mut lines: Vec<&str> = text.trim_end().lines().collect();
    let mut files = Vec::new();
    while let Some(last) = lines.last() {
        let path = last.trim();
        if !paths::is_uploaded(path) {
            break;
        }
        let name = paths::file_name(path).to_string();
        let lower = name.to_ascii_lowercase();
        let image = [".png", ".jpg", ".jpeg", ".gif", ".webp", ".heic"].iter().any(|ext| lower.ends_with(ext));
        files.push(Attachment {
            name,
            image,
            path: Some(path.to_string()),
            thumb: None,
        });
        lines.pop();
    }
    files.reverse();
    (lines.join("\n").trim_end().to_string(), files)
}

/// How a call ended, as the mod tells it.
struct End<'a> {
    result: &'a Value,
    text: &'a str,
    error: bool,
    deny: Option<&'a str>,
}

fn status_of(end: Option<&End>) -> Status {
    let Some(end) = end else {
        return Status::Running;
    };
    if end.deny.is_some() {
        return Status::Declined;
    }
    if end.error {
        let text = end.text.to_ascii_lowercase();
        let declined = text.contains("doesn't want to proceed") || text.contains("was rejected") || text.contains("declined");
        return if declined { Status::Declined } else { Status::Failed };
    }
    if end.result["interrupted"].as_bool() == Some(true) {
        return Status::Failed;
    }
    Status::Done
}

/// A tool call as an item, from what it was asked and, once it ended, how.
fn tool_item(id: &str, tool: &str, input: &Value, end: Option<&End>, cwd: Option<&str>) -> Item {
    let id = id.to_string();
    let status = status_of(end);
    let field = |key: &str| input[key].as_str().unwrap_or_default().to_string();
    let file = || shown(field("file_path"), cwd);
    match tool {
        "Bash" | "PowerShell" => {
            let output = match end {
                Some(end) => {
                    let out = end.result["stdout"].as_str().unwrap_or_default();
                    let err = end.result["stderr"].as_str().unwrap_or_default();
                    let joined = [out, err].iter().filter(|s| !s.trim().is_empty()).cloned().collect::<Vec<_>>().join("\n");
                    if joined.is_empty() {
                        end.text.to_string()
                    } else {
                        joined
                    }
                }
                None => String::new(),
            };
            let exit = end.filter(|end| end.error).and_then(|end| {
                end.text
                    .lines()
                    .find_map(|line| line.trim().strip_prefix("Exit code ").and_then(|n| n.trim().parse().ok()))
            });
            Item::Command {
                id,
                command: head(&field("command"), TEXT_KEPT),
                status,
                output: tail(&output, OUTPUT_KEPT),
                exit,
                looks: Vec::new(),
                pictures: Vec::new(),
            }
        }
        "Read" => {
            let path = field("file_path");
            let seen = status == Status::Done && super::thumb::is_picture_path(&path);
            let mut item = look(id, format!("read {}", file()), LookKind::Read, file(), status);
            if let Item::Command { pictures, looks, .. } = &mut item {
                // Shown from where the agent works; opened from where it is.
                if paths::is_whole(&path) {
                    if let Some(look) = looks.first_mut() {
                        look.path = Some(path.clone());
                    }
                }
                // A picture it read: shown under the line.
                if seen {
                    pictures.push(super::thumb::picture_file(&path));
                }
            }
            item
        }
        "Grep" => {
            let pattern = field("pattern");
            look(id, format!("grep {pattern}"), LookKind::Search, pattern, status)
        }
        "Glob" => {
            let pattern = field("pattern");
            look(id, format!("glob {pattern}"), LookKind::Search, pattern, status)
        }
        "LS" => {
            let dir = shown(field("path"), cwd);
            look(id, format!("ls {dir}"), LookKind::List, dir, status)
        }
        "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => {
            let files = edited_files(tool, input, end, cwd);
            if files.is_empty() {
                Item::Tool {
                    id,
                    name: tool.to_string(),
                    detail: file(),
                    status,
                    pictures: Vec::new(),
                }
            } else {
                Item::Edit { id, status, files }
            }
        }
        "WebSearch" => Item::Tool {
            id,
            name: "web_search".into(),
            detail: head(&field("query"), DETAIL_KEPT),
            status,
            pictures: Vec::new(),
        },
        "WebFetch" => Item::Tool {
            id,
            name: "web_fetch".into(),
            detail: head(&field("url"), DETAIL_KEPT),
            status,
            pictures: Vec::new(),
        },
        "Task" | "Agent" => Item::Tool {
            id,
            name: "agent".into(),
            detail: head(
                input["description"].as_str().or(input["prompt"].as_str()).unwrap_or_default(),
                DETAIL_KEPT,
            ),
            status,
            pictures: Vec::new(),
        },
        "AskUserQuestion" => {
            let mut detail = questions_of(&input["questions"]);
            if let Some(answers) = end.and_then(|end| end.result["answers"].as_object()) {
                for answer in answers.values().filter_map(Value::as_str) {
                    detail.push_str(&format!("\n→ {answer}"));
                }
            }
            Item::Tool {
                id,
                name: "question".into(),
                detail: head(&detail, DETAIL_KEPT * 4),
                status,
                pictures: Vec::new(),
            }
        }
        "Skill" => Item::Tool {
            id,
            name: "skill".into(),
            detail: head(&field("skill"), DETAIL_KEPT),
            status,
            pictures: Vec::new(),
        },
        "TodoWrite" => {
            let todos = input["todos"].as_array().cloned().unwrap_or_default();
            let doing = todos
                .iter()
                .find(|t| t["status"] == "in_progress")
                .and_then(|t| t["activeForm"].as_str().or(t["content"].as_str()))
                .unwrap_or_default();
            Item::Tool {
                id,
                name: "todo".into(),
                detail: head(doing, DETAIL_KEPT),
                status,
                pictures: Vec::new(),
            }
        }
        "ExitPlanMode" => Item::Tool {
            id,
            name: "plan".into(),
            detail: head(field("plan").lines().find(|l| !l.trim().is_empty()).unwrap_or_default().trim(), DETAIL_KEPT),
            status,
            pictures: Vec::new(),
        },
        _ => Item::Tool {
            id,
            name: tool_name(tool),
            detail: brief(input),
            status,
            pictures: Vec::new(),
        },
    }
}

/// The files a change touched: as the tool tells once it is done (its
/// patch), else made up from what it was asked.
fn edited_files(tool: &str, input: &Value, end: Option<&End>, cwd: Option<&str>) -> Vec<crate::FileEdit> {
    let path = input["file_path"].as_str().or(input["notebook_path"].as_str()).unwrap_or_default();
    if path.is_empty() {
        return Vec::new();
    }
    let path = shown(path.to_string(), cwd);
    if let Some(hunks) = end.and_then(|end| end.result["structuredPatch"].as_array()).filter(|h| !h.is_empty()) {
        let diff = hunks
            .iter()
            .map(|hunk| {
                let n = |key: &str| hunk[key].as_u64().unwrap_or(0);
                let lines: Vec<&str> = hunk["lines"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
                format!(
                    "@@ -{},{} +{},{} @@\n{}",
                    n("oldStart"),
                    n("oldLines"),
                    n("newStart"),
                    n("newLines"),
                    lines.join("\n")
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        return capped(vec![file_edit(&path, &diff)]);
    }
    let lines = |text: &str, sign: char| -> Vec<String> { text.lines().map(|l| format!("{sign}{l}")).collect() };
    let change = |old: &str, new: &str| -> String {
        let mut body = lines(old, '-');
        body.extend(lines(new, '+'));
        format!("@@\n{}", body.join("\n"))
    };
    let diff = match tool {
        "Write" => format!("@@\n{}", lines(input["content"].as_str().unwrap_or_default(), '+').join("\n")),
        "Edit" => change(
            input["old_string"].as_str().unwrap_or_default(),
            input["new_string"].as_str().unwrap_or_default(),
        ),
        "MultiEdit" => input["edits"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|edit| {
                change(
                    edit["old_string"].as_str().unwrap_or_default(),
                    edit["new_string"].as_str().unwrap_or_default(),
                )
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return Vec::new(),
    };
    vec![file_edit(&path, &diff)]
}

/// History, as the session keeps it (its rows: a prompt, a block of an
/// answer, a call's results), as items.
fn history_items(rows: &[Value], cwd: Option<&str>) -> Vec<Item> {
    let mut items: Vec<Item> = Vec::new();
    for row in rows {
        let uuid = row["uuid"].as_str().unwrap_or_default();
        let text = row["text"].as_str().unwrap_or_default();
        match row["role"].as_str() {
            Some("user") => {
                if text.trim().is_empty() {
                    continue;
                }
                match said(uuid, text, 0, cwd) {
                    Some(Said::Item(item)) => items.push(item),
                    Some(Said::Output(id, output)) => items.push(Item::Text { id, text: output }),
                    None => {}
                }
            }
            Some("assistant") => {
                if !text.trim().is_empty() && !uuid.is_empty() {
                    items.push(Item::Text {
                        id: uuid.to_string(),
                        text: head(text, TEXT_KEPT),
                    });
                }
                for call in row["tools"].as_array().into_iter().flatten() {
                    let Some(id) = call["id"].as_str() else {
                        continue;
                    };
                    let tool = call["tool"].as_str().unwrap_or_default();
                    let answered = !call["text"].is_null() || !call["result"].is_null();
                    let end = End {
                        result: &call["result"],
                        text: call["text"].as_str().unwrap_or_default(),
                        error: call["error"].as_bool().unwrap_or(false),
                        deny: None,
                    };
                    let mut item = tool_item(id, tool, &call["input"], answered.then_some(&end), cwd);
                    // The pictures the call gave back, the newest few: kept
                    // as files, as they are when they come live.
                    if let Item::Command { pictures, .. } | Item::Tool { pictures, .. } = &mut item {
                        let seen = super::thumb::pictures_in(&call["pictures"]);
                        if !seen.is_empty() {
                            *pictures = seen;
                        }
                    }
                    items.push(item);
                }
            }
            _ => {}
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(pane: u64, mux: Option<&str>) -> Target {
        Target {
            pane,
            agent: "claude".into(),
            cwd: None,
            mux_socket: mux.map(str::to_string),
        }
    }

    #[test]
    fn the_module_carries_its_mark_and_version() {
        assert!(MODULE.starts_with(MARK));
        assert!(version_of(MODULE) >= 1);
    }

    #[test]
    fn a_load_by_itself_waits_its_turn_and_is_typed_twice_at_most() {
        use crate::LoadWait;
        let now = Instant::now();
        let mut load = AutoLoad::default();
        // Not in Claude Code's folder: put in first.
        assert_eq!(load.step(false, true, AgentHere::Resting, Some(true), now), LoadStep::Install);
        // In a turn, something typed, no field on show: it waits.
        assert_eq!(load.step(true, true, AgentHere::Working, Some(true), now), LoadStep::Wait(LoadWait::Turn));
        assert_eq!(load.step(true, true, AgentHere::Resting, Some(false), now), LoadStep::Wait(LoadWait::Field));
        assert_eq!(load.step(true, true, AgentHere::Unknown, None, now), LoadStep::Wait(LoadWait::Screen));
        // At rest, the field empty: typed on the second look in a row, and
        // not again while it loads.
        assert_eq!(load.step(true, true, AgentHere::Resting, Some(true), now), LoadStep::Wait(LoadWait::Typed));
        assert_eq!(load.step(true, true, AgentHere::Resting, Some(false), now), LoadStep::Wait(LoadWait::Field), "someone typing");
        assert_eq!(load.step(true, true, AgentHere::Resting, Some(true), now), LoadStep::Wait(LoadWait::Typed));
        assert_eq!(load.step(true, true, AgentHere::Resting, Some(true), now), LoadStep::Type);
        load.typed(now);
        assert_eq!(
            load.step(true, true, AgentHere::Resting, Some(true), now + LOADING / 2),
            LoadStep::Wait(LoadWait::Typed)
        );
        // Nothing came of it: once more, as things allow.
        let later = now + LOADING;
        assert_eq!(load.step(true, true, AgentHere::Working, Some(true), later), LoadStep::Wait(LoadWait::Turn));
        assert_eq!(load.step(true, true, AgentHere::Resting, Some(true), later), LoadStep::Wait(LoadWait::Typed));
        assert_eq!(load.step(true, true, AgentHere::Resting, Some(true), later), LoadStep::Type);
        load.typed(later);
        // Twice is all: the person is asked, and stays asked.
        let last = later + LOADING;
        assert_eq!(load.step(true, true, AgentHere::Resting, Some(true), last), LoadStep::Ask);
        assert_eq!(load.step(true, true, AgentHere::Resting, Some(true), last + LOADING), LoadStep::Ask);
        // Their Load starts it all over again.
        load.again();
        load.step(true, true, AgentHere::Resting, Some(true), last);
        assert_eq!(load.step(true, true, AgentHere::Resting, Some(true), last), LoadStep::Type);
        // A pane nothing can be typed into, or one Claude has left: asked
        // at once.
        assert_eq!(AutoLoad::default().step(true, false, AgentHere::Resting, Some(true), now), LoadStep::Ask);
        assert_eq!(AutoLoad::default().step(true, true, AgentHere::Gone, Some(true), now), LoadStep::Ask);
    }

    #[test]
    fn only_a_windows_installation_requests_loopback() {
        let unix: Value = serde_json::from_str(manifest(false)).unwrap();
        let mut windows: Value = serde_json::from_str(manifest(true)).unwrap();
        assert_eq!(unix["network"]["hosts"], json!([]));
        assert_eq!(windows["network"]["hosts"], json!(["127.0.0.1"]));
        windows["network"]["hosts"] = json!([]);
        assert_eq!(windows, unix);
        let home = tempfile::tempdir().unwrap();
        let dir = install_in(home.path()).unwrap();
        let file = dir.join(".claude-plugin/plugin.json");
        std::fs::write(&file, manifest(!cfg!(windows))).unwrap();
        assert!(refresh_in(home.path()).unwrap());
        assert_eq!(std::fs::read_to_string(file).unwrap(), manifest(cfg!(windows)));
    }

    #[test]
    fn install_puts_the_mod_in_and_leaves_others_alone() {
        let claude = tempfile::tempdir().unwrap();
        let dir = install_in(claude.path()).unwrap();
        assert_eq!(dir, claude.path().join("skills").join(MOD_NAME));
        for (name, text) in mod_files() {
            assert_eq!(std::fs::read_to_string(dir.join(name)).unwrap(), text, "{name}");
        }
        // An older one of ours is brought up to date; a newer one is kept.
        let module = dir.join("hooks/register.ts");
        std::fs::write(&module, format!("{MARK}\nconst MOD_VERSION = 0\n")).unwrap();
        install_in(claude.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&module).unwrap(), MODULE);
        let newer = format!("{MARK}\nconst MOD_VERSION = {}\n", version_of(MODULE) + 1);
        std::fs::write(&module, &newer).unwrap();
        install_in(claude.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&module).unwrap(), newer);
        // Someone else's folder of the same name is left as it is.
        std::fs::write(&module, "// someone else's\n").unwrap();
        assert!(install_in(claude.path()).is_err());
        assert_eq!(std::fs::read_to_string(&module).unwrap(), "// someone else's\n");
        let other = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(other.path().join("skills").join(MOD_NAME)).unwrap();
        std::fs::write(other.path().join("skills").join(MOD_NAME).join("SKILL.md"), "mine").unwrap();
        assert!(install_in(other.path()).is_err());
        // No Claude Code here: nothing is made.
        let none = claude.path().join("not-there");
        assert!(install_in(&none).is_err());
        assert!(!none.exists());
    }

    #[test]
    fn a_server_start_only_freshens_a_mod_put_in_before_and_remove_takes_ours_out() {
        let claude = tempfile::tempdir().unwrap();
        let dir = claude.path().join("skills").join(MOD_NAME);
        // None there, or taken out by the person: none is put in.
        assert!(!refresh_in(claude.path()).unwrap());
        assert!(!dir.exists());
        // An older one of ours: brought up to date.
        install_in(claude.path()).unwrap();
        let module = dir.join("hooks/register.ts");
        std::fs::write(&module, format!("{MARK}\nconst MOD_VERSION = 0\n")).unwrap();
        assert!(refresh_in(claude.path()).unwrap());
        assert_eq!(std::fs::read_to_string(&module).unwrap(), MODULE);
        assert!(!refresh_in(claude.path()).unwrap(), "already up to date");
        // Taken out, and not again; something put beside it stays.
        std::fs::write(dir.join("hooks/mine.ts"), "// mine").unwrap();
        assert!(remove_from(claude.path()).unwrap());
        assert!(mod_files().iter().all(|(name, _)| !dir.join(name).exists()));
        assert_eq!(std::fs::read_to_string(dir.join("hooks/mine.ts")).unwrap(), "// mine");
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(!remove_from(claude.path()).unwrap());
        assert!(!refresh_in(claude.path()).unwrap());
        assert!(!dir.exists());
        // Someone else's of the name is neither freshened nor taken out.
        std::fs::create_dir_all(module.parent().unwrap()).unwrap();
        std::fs::write(&module, "// someone else's\n").unwrap();
        assert!(!refresh_in(claude.path()).unwrap());
        assert!(remove_from(claude.path()).is_err());
        assert_eq!(std::fs::read_to_string(&module).unwrap(), "// someone else's\n");
    }

    #[test]
    fn a_note_is_found_for_its_pane_while_its_claude_lives() {
        let dir = tempfile::tempdir().unwrap();
        // A process of pane 7's, as a Claude in it would be.
        let mut claude =
            crate::process::started(crate::process::resting().env("WEZTERM_PANE", "7"));
        let me = claude.id();
        let note = |pid: u32, pane: u64, mux: &str| format!(r#"{{"agent":"claude","pid":{pid},"pane":{pane},"mux_socket":"{mux}","version":1}}"#);
        std::fs::write(dir.path().join(format!("claude-{me}.json")), note(me, 7, "/run/a")).unwrap();
        std::fs::write(dir.path().join("claude-2.json"), note(u32::MAX - 7, 8, "/run/a")).unwrap();
        std::fs::write(dir.path().join("pi-1.json"), note(me, 9, "/run/a")).unwrap();
        assert_eq!(find(dir.path(), &target(7, None)).map(|n| n.pid), Some(me));
        assert_eq!(find(dir.path(), &target(7, Some("/run/a"))).map(|n| n.pid), Some(me));
        assert!(find(dir.path(), &target(7, Some("/run/b"))).is_none(), "another mux's pane 7");
        assert!(find(dir.path(), &target(8, None)).is_none(), "its Claude is gone");
        assert!(find(dir.path(), &target(9, None)).is_none(), "Pi's note");
        // A note whose pid a process of another pane took: this test's, whose
        // environment is read on every system (macOS may keep the child's back).
        let other = std::process::id();
        std::fs::write(dir.path().join(format!("claude-{other}.json")), note(other, 987_654_321, "/run/a")).unwrap();
        if cfg!(any(target_os = "linux", target_os = "macos", windows)) {
            assert!(find(dir.path(), &target(987_654_321, None)).is_none(), "not that pane's process");
        }
        let _ = claude.kill();
        let _ = claude.wait();
    }

    #[test]
    fn what_gone_processes_left_is_taken_away() {
        let dir = tempfile::tempdir().unwrap();
        let me = std::process::id();
        let gone = u32::MAX - 7;
        for name in [
            format!("claude-{me}.json"),
            format!("claude-{gone}.json"),
            format!("claude-{me}-{gone}.sock"),
            format!("claude-{me}-{me}.sock"),
            format!("claude-{me}-{gone}.port"),
            format!("claude-{me}-{gone}.unix"),
            format!("claude-{me}-{me}.port"),
            format!("claude-{me}-{me}.unix"),
            format!("claude-{me}-{gone}.abc-1.ev"),
            format!("claude-{me}-{me}.abc-1.ev"),
            "pi-1.json".into(),
        ] {
            std::fs::write(dir.path().join(name), "").unwrap();
        }
        forget_stale(dir.path());
        let mut left: Vec<String> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        let mut want = vec![
            format!("claude-{me}-{me}.port"),
            format!("claude-{me}-{me}.sock"),
            format!("claude-{me}-{me}.unix"),
            format!("claude-{me}-{me}.abc-1.ev"),
            format!("claude-{me}.json"),
            "pi-1.json".to_string(),
        ];
        want.sort();
        assert_eq!(left, want);
    }

    #[test]
    fn requests_are_read_whole() {
        let raw = b"POST /ev?copy=a%20b&ack=3 HTTP/1.1\r\nHost: bridge\r\nContent-Length: 4\r\n\r\n{\"x\"";
        let mut raw = std::io::Cursor::new(raw.to_vec());
        let request = read_request(&mut raw).unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/ev");
        assert_eq!(request.query["copy"], "a b");
        assert_eq!(request.query["ack"], "3");
        assert_eq!(
            read_body(&mut raw, request.length).unwrap().unwrap(),
            b"{\"x\""
        );
        let cut = b"GET /ops HTTP/1.1\r\nContent-Length: 10\r\n\r\nshort";
        let mut cut = std::io::Cursor::new(cut.to_vec());
        let request = read_request(&mut cut).unwrap();
        assert!(read_body(&mut cut, request.length).is_err());
        assert_eq!(unescape("%E2%82%AC%zz+"), "€%zz ");
        // One that says no more, says no path, or never ends.
        let long = [b"GET /ops HTTP/1.1\r\nX: ".to_vec(), vec![b'x'; MAX_HEAD]].concat();
        for bad in [
            b"".to_vec(),
            b"GET /ops HTTP/1.1\r\nHost: b\r\n".to_vec(),
            b"GET\r\n\r\n".to_vec(),
            long,
        ] {
            assert!(read_request(&mut std::io::Cursor::new(bad)).is_err());
        }
        // More than one may carry is read past, not kept.
        let mut long = BufReader::new(std::io::repeat(b'x').take(MAX_BODY as u64 + 1));
        assert!(read_body(&mut long, MAX_BODY + 1).unwrap().is_none());
        assert_eq!(long.read(&mut [0; 1]).unwrap(), 0);
    }

    #[test]
    fn a_post_too_long_for_one_request_is_put_together() {
        let link = Link::default();
        let (tx, rx) = mpsc::channel();
        let whole = json!({ "copy": "a", "events": [{ "t": "row", "text": "é€".repeat(20) }, { "t": "done" }] }).to_string();
        let post = |query: &str, body: &[u8]| {
            let head = format!("POST /ev{query} HTTP/1.1\r\n\r\n");
            let request = read_request(&mut head.as_bytes()).unwrap();
            answer(&request, Some(body.to_vec()), &link, &tx).0
        };
        let told = || match rx.try_recv() {
            Ok(Input::Agent(Piece::Events(copy, events))) => {
                json!({ "copy": copy, "events": events }).to_string()
            }
            _ => String::new(),
        };
        // Cut anywhere, it is one post again, and said once it is whole.
        for size in [7, 40, 1000] {
            let pieces: Vec<&[u8]> = whole.as_bytes().chunks(size).collect();
            for (part, piece) in pieces.iter().enumerate() {
                assert_eq!(told(), "");
                let more = if part + 1 < pieces.len() {
                    "&more=1"
                } else {
                    ""
                };
                assert_eq!(post(&format!("?copy=a&part={part}{more}"), piece), 200);
            }
            assert_eq!(told(), whole);
        }
        // Not a piece: whole as it is.
        assert_eq!((post("", whole.as_bytes()), told()), (200, whole.clone()));
        // One that does not go on from the last, or is another copy's, is
        // left out with what came before it; the next post is taken.
        let (start, rest) = whole.as_bytes().split_at(30);
        assert_eq!(
            answer(
                &read_request(&mut "POST /ev HTTP/1.1\r\n\r\n".as_bytes()).unwrap(),
                Some(b"{}".to_vec()),
                &link,
                &tx
            )
            .1,
            json!({ "parts": true })
        );
        told();
        for (first, second) in [
            ("?copy=a&part=0&more=1", "?copy=a&part=2"),
            ("?copy=a&part=0&more=1", "?copy=b&part=1"),
            ("?copy=a&part=0", "?copy=a&part=1"),
        ] {
            post(first, start);
            told();
            assert_eq!(
                (post(second, rest), told()),
                (413, String::new()),
                "{first} {second}"
            );
            post("?copy=a&part=0&more=1", start);
            assert_eq!((post("?copy=a&part=1", rest), told()), (200, whole.clone()));
        }
        // More than one post may carry is not kept.
        let much = vec![b'x'; MAX_BODY / 2 + 1];
        assert_eq!(post("?copy=a&part=0&more=1", &much), 200);
        assert_eq!(post("?copy=a&part=1&more=1", &much), 413);
        assert!(lock(&link).pieces.is_empty());
        // A copy a reload ended may still post as the new one does.
        assert_eq!(post("?copy=b&part=0&more=1", start), 200);
        assert_eq!(post("?copy=a&part=0&more=1", start), 200);
        assert_eq!((post("?copy=b&part=1", rest), told()), (200, whole.clone()));
        assert_eq!((post("?copy=a&part=1", rest), told()), (200, whole.clone()));
        // The half posts of many are not kept.
        for copy in 0..COPIES_POSTING * 3 {
            post(&format!("?copy=c{copy}&part=0&more=1"), start);
            assert!(lock(&link).pieces.len() <= COPIES_POSTING);
        }
    }

    /// What a request is answered, whichever way it goes: all of it.
    fn asked(mut stream: impl Connection, request: &str) -> String {
        stream.read_within(Duration::from_secs(20)).unwrap();
        let _ = stream.write_all(request.as_bytes());
        let mut said = Vec::new();
        let _ = stream.read_to_end(&mut said);
        String::from_utf8(said).unwrap()
    }

    fn asked_of_port(port: u16, request: &str) -> String {
        asked(TcpStream::connect(("127.0.0.1", port)).unwrap(), request)
    }

    #[test]
    fn over_a_port_only_what_shows_the_key_is_served() {
        only_what_shows_the_key_is_served(|port, _, request| asked_of_port(port, request));
    }

    #[test]
    fn over_the_socket_beside_it_too() {
        only_what_shows_the_key_is_served(|_, socket, request| {
            asked(UnixStream::connect(socket).unwrap(), request)
        });
    }

    fn only_what_shows_the_key_is_served(asked: fn(u16, &Path, &str) -> String) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("claude-1-2.port");
        let (tx, rx) = mpsc::channel();
        let listening = listen_on_port(file.clone(), &tx).unwrap();
        let (port, socket, key) = Key::read(&file);
        let events = r#"{"copy":"a","events":[{"t":"hello"}]}"#;
        let ask = |method: &str, path: &str, shown: &str, body: &str| {
            let length = body.len();
            asked(
                port,
                &socket,
                &format!("{method} {path} HTTP/1.1\r\nhost: a\r\nX-ThinkTerm-Shown: {shown}\r\nX-ThinkTerm-Word: w1\r\ncontent-length: {length}\r\n\r\n{body}"),
            )
        };
        let shown = |method: &str, path: &str| key.shown("w1", &format!("{method} {path}"));
        // Whether an answer shows that it is the bridge's, whole.
        let proven = |said: &str| {
            let (head, body) = said.split_once("\r\n\r\n").unwrap_or_default();
            let status = head
                .split(' ')
                .nth(1)
                .unwrap_or_default()
                .parse()
                .unwrap_or_default();
            head.contains(&format!(
                "\r\nx-thinkterm-proof: {}\r\n",
                key.proof("w1", status, body)
            ))
        };
        enqueue(&listening.link, json!({ "op": "send", "text": "one" }));
        let beside = dir.path().join("claude-1-2.a-1.ev");
        std::fs::write(&beside, events).unwrap();

        // One that shows nothing, or something else, or what another request
        // showed, learns that this is the bridge and no more, and what it
        // says goes nowhere.
        let proof = ask("GET", "/proof", "", "");
        assert!(
            proof.starts_with("HTTP/1.1 200 OK\r\n")
                && proven(&proof)
                && proof.ends_with("\r\n\r\n{}"),
            "{proof}"
        );
        for shown in [
            "",
            "00",
            &key.proof("mod", 200, "{}"),
            &"0".repeat(64),
            &shown("GET", "/proof"),
        ] {
            for (method, path, body) in [
                ("GET", "/ops?copy=x&ack=9", ""),
                ("GET", "/answer?key=k", ""),
                ("POST", "/ev", events),
                ("POST", "/ev?file=a-1", ""),
                ("GET", "/none", ""),
            ] {
                let refused = ask(method, path, shown, body);
                assert!(
                    refused.is_empty()
                        || (refused.starts_with("HTTP/1.1 403 Forbidden\r\n")
                            && refused.ends_with("\r\n\r\n{}")),
                    "{refused}"
                );
            }
        }
        assert!(rx.try_recv().is_err() && beside.exists());
        assert!(lock(&listening.link).seen.is_none() && lock(&listening.link).copies.is_empty());

        // The mod is served, each answer proven, whether what it says comes
        // with the request or is in a file.
        let served =
            |method: &str, path: &str, body: &str| ask(method, path, &shown(method, path), body);
        for (path, body) in [("/ev", events), ("/ev?copy=a&file=a-1", "")] {
            let taken = served("POST", path, body);
            assert!(
                proven(&taken) && taken.starts_with("HTTP/1.1 200 "),
                "{taken}"
            );
            match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
                Input::Agent(Piece::Events(copy, events)) => assert_eq!(
                    (copy.as_str(), events),
                    ("a", vec![json!({ "t": "hello" })])
                ),
                _ => panic!("not what was posted"),
            }
        }
        assert!(!beside.exists());
        assert_eq!(
            served("POST", "/ev?copy=a&file=a-1", ""),
            "",
            "a file that is not there"
        );
        let ops = served("GET", "/ops?copy=a&ack=0", "");
        assert!(proven(&ops) && ops.contains(r#""text":"one""#), "{ops}");
        assert!(served("GET", "/none", "").starts_with("HTTP/1.1 404 "));
        assert!(proven(&served("GET", "/proof", "")));

        // Closed, it tells who waits, and lets go of the port and its files.
        let at = socket.clone();
        let last = "GET /ops?copy=a&ack=1";
        let shown = key.shown("", last);
        let waiting = std::thread::spawn(move || {
            asked(
                port,
                &at,
                &format!("{last} HTTP/1.1\r\nx-thinkterm-shown: {shown}\r\n\r\n"),
            )
        });
        std::thread::sleep(Duration::from_millis(300));
        std::fs::write(&beside, events).unwrap();
        let began = Instant::now();
        drop(listening);
        assert!(began.elapsed() < LAST_WAIT, "nothing was left to wait for");
        assert!(waiting.join().unwrap().ends_with(r#"{"closed":true}"#));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        assert!(UnixStream::connect(&socket).is_err());
        while TcpStream::connect(("127.0.0.1", port)).is_ok() {
            assert!(began.elapsed() < Duration::from_secs(5), "still listening");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn a_port_holds_few_strangers_and_not_for_long() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("claude-1-2.port");
        let (tx, _rx) = mpsc::channel();
        let listening = listen_on_port(file.clone(), &tx).unwrap();
        let (port, socket, key) = Key::read(&file);
        // The mod waits for something to do meanwhile: it is no stranger.
        let shown = key.shown("", "GET /ops?copy=a");
        let waiting = std::thread::spawn(move || {
            asked_of_port(
                port,
                &format!("GET /ops?copy=a HTTP/1.1\r\nx-thinkterm-shown: {shown}\r\n\r\n"),
            )
        });
        std::thread::sleep(Duration::from_millis(300));
        let began = Instant::now();
        let silent: Vec<TcpStream> = (0..super::super::door::STRANGERS)
            .map(|_| TcpStream::connect(("127.0.0.1", port)).unwrap())
            .collect();
        std::thread::sleep(Duration::from_millis(300));
        let proof = "GET /proof HTTP/1.1\r\n\r\n";
        assert_eq!(asked_of_port(port, proof), "", "one more than there may be");
        // Any program reaches the port, and none keeps the mod from the socket.
        assert!(asked(UnixStream::connect(&socket).unwrap(), proof).starts_with("HTTP/1.1 200 "));
        enqueue(&listening.link, json!({ "op": "refresh" }));
        assert!(waiting.join().unwrap().contains("refresh"));
        // Those that say nothing are let go, and the next is served.
        while !asked_of_port(port, proof).starts_with("HTTP/1.1 200 ") {
            assert!(began.elapsed() < SHOWN_WITHIN * 3, "still held");
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(began.elapsed() >= SHOWN_WITHIN - Duration::from_secs(1));
        drop(silent);
    }

    #[test]
    fn ops_go_to_the_copy_that_asks_and_again_after_a_reload() {
        let link: Link = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
        enqueue(&link, json!({ "op": "send", "text": "one" }));
        let ops = |copy: &str, ack: u64| take_ops(&link, copy, ack, Duration::ZERO)["ops"].clone();
        let got = ops("a", 0);
        assert_eq!(got.as_array().map(Vec::len), Some(1));
        assert_eq!(got[0]["seq"], 1);
        // Asked again without acknowledging it: the answer was lost (the mod
        // links anew), and it goes again; acknowledged, it is done with. The
        // mod knows by the bridge's name that it is the one it had.
        assert_eq!(ops("a", 0)[0]["seq"], 1);
        let name = lock(&link).name.0.clone();
        assert_eq!(
            take_ops(&link, "a", 1, Duration::ZERO),
            json!({ "bridge": name, "ops": [] })
        );
        assert!(!name.is_empty() && name != lock(&Link::default()).name.0);
        enqueue(&link, json!({ "op": "send", "text": "one" }));
        assert_eq!(ops("a", 1)[0]["seq"], 2);
        // The module reloaded before it said it took it: the new copy gets it,
        // and the old one, still asking while it settles, gets nothing again.
        let again = ops("b", 0);
        assert_eq!(again.as_array().map(Vec::len), Some(1));
        assert_eq!(again[0]["text"], "one");
        assert_eq!(
            take_ops(&link, "a", 0, Duration::ZERO),
            json!({ "gone": true })
        );
        // Acknowledged: gone.
        enqueue(&link, json!({ "op": "interrupt" }));
        let next = ops("b", 2);
        assert_eq!(next.as_array().map(Vec::len), Some(1));
        assert_eq!(next[0]["seq"], 3);
        assert!(lock(&link).ops.iter().all(|slot| slot.seq == 3));
    }

    #[test]
    fn what_waits_goes_to_the_mod_before_the_bridge_ends() {
        let link = Link::default();
        // The mod as it works: it takes the ops, says it has, and asks again.
        let mod_of = |link: &Link| {
            let link = link.clone();
            std::thread::spawn(move || {
                let (mut ack, mut took) = (0, Vec::new());
                loop {
                    let said = {
                        let _asking = Asking::new(&link);
                        take_ops(&link, "a", ack, Duration::from_secs(20))
                    };
                    if said["closed"] == true {
                        return took;
                    }
                    for op in said["ops"].as_array().unwrap() {
                        ack = op["seq"].as_u64().unwrap();
                        took.push(op["text"].as_str().unwrap().to_string());
                    }
                }
            })
        };
        let running = mod_of(&link);
        while lock(&link).asking == 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Said as the phone leaves: the last of it too.
        enqueue(&link, json!({ "op": "send", "text": "one" }));
        enqueue(&link, json!({ "op": "send", "text": "two" }));
        let began = Instant::now();
        say_goodbye(&link, Duration::from_secs(10));
        assert!(began.elapsed() < Duration::from_secs(5));
        assert_eq!(running.join().unwrap(), ["one", "two"]);
        assert!(lock(&link).closed && lock(&link).ops.is_empty());

        // An answer given goes too; what is only asked waits on, for another
        // bridge.
        let link = Link::default();
        lock(&link)
            .answers
            .insert("k".into(), json!({ "behavior": "allow" }));
        lock(&link).closing = true;
        assert_eq!(
            take_answer(&link, "k", Duration::ZERO),
            json!({ "answer": { "behavior": "allow" } })
        );
        assert_eq!(
            take_answer(&link, "k", Duration::ZERO),
            json!({ "closed": true })
        );

        // One not heard from, or no longer, is not waited for; one that does
        // not come back for what is there, not for long.
        for (seen, waits) in [
            (None, false),
            (Some(OPS_WAIT * 2), false),
            (Some(Duration::ZERO), true),
        ] {
            let link = Link::default();
            lock(&link).seen = seen.and_then(|ago| Instant::now().checked_sub(ago));
            enqueue(&link, json!({ "op": "send", "text": "one" }));
            let wait = Duration::from_millis(400);
            let began = Instant::now();
            say_goodbye(&link, wait);
            assert_eq!(
                began.elapsed() >= wait,
                waits && lock(&link).seen.is_some(),
                "{seen:?}"
            );
            assert!(began.elapsed() < wait * 10 && lock(&link).closed);
        }
    }

    #[test]
    fn a_connection_that_cannot_be_taken_is_not_asked_for_in_a_spin() {
        let link = Link::default();
        let tries = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let tried = tries.clone();
        let none = std::iter::from_fn(move || {
            tried.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Some(Err::<(), _>(std::io::Error::other("too many files open")))
        });
        take_connections(none, &link, |()| None::<fn() -> std::io::Result<()>>);
        std::thread::sleep(ACCEPT_AGAIN * 5);
        lock(&link).closed = true;
        let tries = tries.load(std::sync::atomic::Ordering::Relaxed);
        assert!((1..=6).contains(&tries), "{tries}");
    }

    #[test]
    fn a_closing_bridge_keeps_the_link_until_the_answer_is_collected() {
        let link = Link::default();
        let answer = json!({"behavior":"deny"});
        lock(&link).answers.insert("mine".into(), answer.clone());
        let closing = link.clone();
        let end = std::thread::spawn(move || say_goodbye(&closing, Duration::from_secs(5)));
        let start = Instant::now();
        while !lock(&link).closing {
            assert!(start.elapsed() < Duration::from_secs(3));
            std::thread::yield_now();
        }
        // The mod is polling a different bridge for this approval. It can
        // ask for work or for another answer on this link in the meantime.
        let ops = take_ops(&link, "a", 0, Duration::ZERO);
        assert_eq!(ops["ops"], json!([]));
        assert_eq!(take_answer(&link, "other", Duration::ZERO), json!({}));
        assert!(!lock(&link).closed);
        assert_eq!(
            take_answer(&link, "mine", Duration::ZERO),
            json!({"answer":answer})
        );
        end.join().unwrap();
        assert_eq!(
            take_ops(&link, "a", 0, Duration::ZERO),
            json!({"closed":true})
        );
    }

    #[test]
    fn closing_ops_wakes_when_the_answer_is_taken_or_shutdown_expires() {
        for collect in [true, false] {
            let link = Link::default();
            lock(&link)
                .answers
                .insert("pending".into(), json!({"behavior":"allow"}));
            let other = link.clone();
            let poll = std::thread::spawn(move || {
                let _guard = Asking::new(&other);
                take_ops(&other, "a", 0, Duration::from_secs(5))
            });
            let start = Instant::now();
            while lock(&link).seen.is_none() {
                assert!(start.elapsed() < Duration::from_secs(3));
                std::thread::yield_now();
            }
            let other = link.clone();
            let wait = if collect {
                Duration::from_secs(5)
            } else {
                Duration::from_millis(50)
            };
            let closing = std::thread::spawn(move || say_goodbye(&other, wait));
            if collect {
                while !lock(&link).closing {
                    assert!(start.elapsed() < Duration::from_secs(3));
                    std::thread::yield_now();
                }
                assert_eq!(
                    take_answer(&link, "pending", Duration::ZERO)["answer"]["behavior"],
                    "allow"
                );
            }
            closing.join().unwrap();
            assert_eq!(poll.join().unwrap()["closed"], true);
            assert!(start.elapsed() < Duration::from_secs(4));
            assert_eq!(
                take_answer(&link, "pending", Duration::ZERO)["closed"],
                true
            );
        }
    }

    #[test]
    fn an_answer_waits_for_its_taker() {
        let link: Link = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
        assert_eq!(take_answer(&link, "k", Duration::ZERO), json!({}));
        lock(&link).answers.insert("k".into(), json!({ "behavior": "allow" }));
        assert_eq!(take_answer(&link, "k", Duration::ZERO), json!({ "answer": { "behavior": "allow" } }));
        lock(&link).gone.insert("k".into());
        assert_eq!(take_answer(&link, "k", Duration::ZERO), json!({ "gone": true }));
    }

    #[test]
    fn claudes_field_is_read_from_its_screen() {
        let rule = "────────────────────────────────";
        let screen = |field: &str| vec!["● said".to_string(), rule.into(), field.to_string(), rule.into(), "  ⏸ manual mode on".into()];
        assert_eq!(field_empty(&screen("❯ ")), Some(true));
        assert_eq!(field_empty(&screen("❯ half a sentence")), Some(false));
        assert_eq!(field_empty(&screen("no prompt sign")), None);
        assert_eq!(field_empty(&["nothing drawn".to_string()]), None);
    }

    /// The rows of a session as `$.session.messages` gives them, cut down
    /// as the mod sends them: taken from a sandboxed Claude Code 2.1.331.
    fn sample_rows() -> Vec<Value> {
        serde_json::from_value(json!([
            {"role": "user", "uuid": "u1", "text": "PROBE:hello", "tools": [], "results": 0},
            {"role": "assistant", "uuid": "a0", "text": "", "tools": [], "results": 0},
            {"role": "assistant", "uuid": "a1", "text": "Hello **there**.", "tools": [], "results": 0},
            {"role": "user", "uuid": "u2", "text": "run it\n/home/me/ThinkTerm_Uploads/shot.png", "tools": [], "results": 0},
            {"role": "assistant", "uuid": "a2", "text": "", "results": 0, "tools": [
                {"id": "t1", "tool": "Bash", "input": {"command": "echo hi", "description": "Say hi"},
                 "result": {"stdout": "hi", "stderr": "", "interrupted": false}, "text": "hi", "error": false}]},
            {"role": "user", "uuid": "u3", "text": "", "tools": [], "results": 1},
            {"role": "assistant", "uuid": "a3", "text": "", "results": 0, "tools": [
                {"id": "t2", "tool": "Edit", "input": {"file_path": "/w/probe.txt", "old_string": "two", "new_string": "TWO"},
                 "result": {"filePath": "/w/probe.txt", "structuredPatch": [{"oldStart": 1, "oldLines": 3, "newStart": 1, "newLines": 3,
                   "lines": [" one", "-two", "+TWO", " three"]}]}, "text": "The file was updated.", "error": false}]},
            {"role": "assistant", "uuid": "a4", "text": "", "results": 0, "tools": [
                {"id": "t3", "tool": "Write", "input": {"file_path": "/w/x.txt", "content": "a"},
                 "text": "The user doesn't want to proceed with this tool use.", "error": true}]},
            {"role": "user", "uuid": "u4", "text": "[Request interrupted by user for tool use]", "tools": [], "results": 0},
            {"role": "user", "uuid": "u5", "text": "<command-name>/effort</command-name>\n            <command-message>effort</command-message>\n            <command-args>high</command-args>", "tools": [], "results": 0},
            {"role": "user", "uuid": "u6", "text": "<local-command-stdout>Set effort level to \u{1b}[1mhigh\u{1b}[22m</local-command-stdout>", "tools": [], "results": 0},
            {"role": "user", "uuid": "u7", "text": "This session is being continued from a previous conversation that ran out of context.", "tools": [], "results": 0},
            {"role": "assistant", "uuid": "a5", "text": "", "results": 0, "tools": [
                {"id": "t4", "tool": "Read", "input": {"file_path": "/w/src/main.rs"}, "text": "fn main", "error": false},
                {"id": "t5", "tool": "mcp__docs__search", "input": {"query": "hooks"}}]}
        ]))
        .unwrap()
    }

    #[test]
    fn history_rows_become_items() {
        let items = history_items(&sample_rows(), Some("/w"));
        let ids: Vec<&str> = items.iter().map(Item::id).collect();
        assert_eq!(ids, ["u1", "a1", "u2", "t1", "t2", "t3", "u4", "u5", "u6", "u7", "t4", "t5"]);
        assert!(matches!(&items[0], Item::User { text, .. } if text == "PROBE:hello"));
        assert!(matches!(&items[2], Item::User { text, attachments, .. }
            if text == "run it" && attachments.len() == 1 && attachments[0].image && attachments[0].name == "shot.png"));
        assert!(matches!(&items[3], Item::Command { command, output, status: Status::Done, .. } if command == "echo hi" && output == "hi"));
        match &items[4] {
            Item::Edit { files, status: Status::Done, .. } => {
                assert_eq!(files[0].path, "probe.txt");
                assert_eq!((files[0].added, files[0].removed), (1, 1));
                assert!(files[0].diff.starts_with("@@ -1,3 +1,3 @@"));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(&items[5], Item::Edit { status: Status::Declined, .. }));
        assert!(matches!(&items[6], Item::Note { note: NoteKind::Interrupted, .. }));
        assert!(matches!(&items[7], Item::User { text, .. } if text == "/effort high"));
        assert!(matches!(&items[8], Item::Text { text, .. } if text == "Set effort level to high"));
        assert!(matches!(&items[9], Item::Note { note: NoteKind::Compacted, .. }));
        assert!(matches!(&items[10], Item::Command { looks, status: Status::Done, .. } if looks[0].target == "src/main.rs"));
        assert!(matches!(&items[11], Item::Tool { name, status: Status::Running, .. } if name == "docs search"));
    }

    /// The lines a chat sent, as events.
    fn lines(buffer: &Arc<Mutex<Vec<u8>>>) -> Vec<Ev> {
        let text = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
        text.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
    }

    struct Sink(Arc<Mutex<Vec<u8>>>);
    impl Write for Sink {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn chat() -> (Chat, Arc<Mutex<Vec<u8>>>, Link) {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let link: Link = Arc::new((Mutex::new(Shared::default()), Condvar::new()));
        let chat = Chat::new(Out::new(Box::new(Sink(buffer.clone()))), link.clone(), Some("/w".into()));
        (chat, buffer, link)
    }

    #[test]
    fn a_turn_streams_then_keeps_its_words_under_one_id() {
        let (mut chat, buffer, link) = chat();
        let t = target(1, None);
        chat.event("c1", &json!({"t": "hello", "mod": 1, "cwd": "/w"}), &t)
            .unwrap();
        assert_eq!(
            take_ops(&link, "c1", 0, Duration::ZERO)["ops"][0]["op"],
            "history"
        );
        chat.event(
            "c1",
            &json!({"t": "rows", "asked": 400, "rows": sample_rows()}),
            &t,
        )
        .unwrap();
        chat.event(
            "c1",
            &json!({"t": "turn", "phase": "start", "turn": "T"}),
            &t,
        )
        .unwrap();
        for word in ["Thinking ", "hard."] {
            chat.event("c1", &json!({"t": "chunk", "turn": "T", "step": 0, "index": 0, "kind": "thinking", "text": word}), &t).unwrap();
        }
        for word in ["Hello ", "world."] {
            chat.event("c1", &json!({"t": "chunk", "turn": "T", "step": 0, "index": 1, "kind": "text", "text": word}), &t).unwrap();
        }
        chat.write_on().unwrap();
        chat.event("c1", &json!({"t": "row", "door": "response", "uuid": "R1", "type": "assistant", "content": [{"type": "thinking", "thinking": "Thinking hard."}]}), &t).unwrap();
        chat.event("c1", &json!({"t": "row", "door": "response", "uuid": "R2", "type": "assistant", "content": [{"type": "text", "text": "Hello world."}]}), &t).unwrap();
        chat.event("c1", &json!({"t": "chunk", "turn": "T", "step": 0, "index": 2, "kind": "tool", "id": "toolu_1", "name": "Bash"}), &t).unwrap();
        chat.event("c1", &json!({"t": "row", "door": "response", "uuid": "R3", "type": "assistant",
            "content": [{"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "ls"}}]}), &t).unwrap();
        // What the tool kept comes before the result's row; either way round
        // the item ends with both.
        chat.event("c1", &json!({"t": "done", "id": "toolu_1", "tool": "Bash", "result": {"stdout": "a\nb", "stderr": ""}}), &t).unwrap();
        chat.event("c1", &json!({"t": "row", "door": "tool-result", "uuid": "R4", "type": "user",
            "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "a\nb", "is_error": false}]}), &t).unwrap();
        chat.event("c1", &json!({"t": "turn", "phase": "end", "turn": "T", "ms": 4200, "aborted": false}), &t).unwrap();
        let evs = lines(&buffer);
        // Partial words, then the same items whole, under the ids they came by.
        let partials: Vec<&Item> = evs.iter().filter_map(|ev| match ev { Ev::Item { item, partial: true } => Some(item), _ => None }).collect();
        assert!(partials.iter().any(|i| matches!(i, Item::Thinking { id, .. } if id == "w-T-0-0")));
        assert!(partials.iter().any(|i| matches!(i, Item::Text { id, text } if id == "w-T-0-1" && text == "Hello world.")));
        let whole: Vec<&Item> = evs.iter().filter_map(|ev| match ev { Ev::Item { item, partial: false } => Some(item), _ => None }).collect();
        assert!(matches!(whole[0], Item::Thinking { id, text } if id == "w-T-0-0" && text == "Thinking hard."));
        assert!(matches!(whole[1], Item::Text { id, text } if id == "w-T-0-1" && text == "Hello world."));
        assert!(matches!(whole[2], Item::Command { id, status: Status::Running, .. } if id == "toolu_1"));
        assert!(matches!(whole[3], Item::Command { id, status: Status::Done, output, .. } if id == "toolu_1" && output == "a\nb"));
        assert!(evs.iter().any(|ev| matches!(ev, Ev::Worked { after, seconds: 4, .. } if after == "toolu_1")));
        assert!(matches!(evs.last(), Some(Ev::State { state: AgentState::Idle, .. })));
        assert!(evs.iter().any(|ev| matches!(ev, Ev::History { reset: true, .. })));
    }

    #[test]
    fn the_session_name_comes_with_the_greeting_and_each_rename() {
        let (mut chat, buffer, _link) = chat();
        let t = target(1, None);
        chat.event("c1", &json!({"t": "hello", "mod": 4, "cwd": "/w", "title": "Phone chat polish"}), &t).unwrap();
        chat.event("c1", &json!({"t": "title", "title": "  Release notes "}), &t).unwrap();
        chat.event("c1", &json!({"t": "title", "title": null}), &t).unwrap();
        let evs = lines(&buffer);
        assert!(evs.iter().any(|ev| matches!(ev, Ev::Hello { title: Some(title), .. } if title == "Phone chat polish")));
        let renames: Vec<Option<String>> = evs.iter().filter_map(|ev| match ev { Ev::Title { title } => Some(title.clone()), _ => None }).collect();
        assert_eq!(renames, [Some("Release notes".to_string()), None]);
        // A mod from before names nothing: no name.
        let (mut older, buffer, _link) = super::tests::chat();
        older.event("c1", &json!({"t": "hello", "mod": 3, "cwd": "/w"}), &t).unwrap();
        assert!(lines(&buffer).iter().any(|ev| matches!(ev, Ev::Hello { title: None, .. })));
    }

    #[test]
    fn a_picture_read_shows_under_its_line() {
        let (mut chat, buffer, _link) = chat();
        let t = target(1, None);
        chat.event("c1", &json!({"t": "hello", "mod": 2, "cwd": "/w"}), &t).unwrap();
        for (id, file) in [("toolu_p", "/w/shot.png"), ("toolu_t", "/w/notes.txt")] {
            chat.event("c1", &json!({"t": "row", "door": "response", "uuid": format!("R-{id}"), "type": "assistant",
                "content": [{"type": "tool_use", "id": id, "name": "Read", "input": {"file_path": file}}]}), &t).unwrap();
            chat.event("c1", &json!({"t": "done", "id": id, "tool": "Read", "result": {"type": "image"}}), &t).unwrap();
            chat.event("c1", &json!({"t": "row", "door": "tool-result", "uuid": format!("U-{id}"), "type": "user",
                "content": [{"type": "tool_result", "tool_use_id": id, "content": []}], "pictures": []}), &t).unwrap();
        }
        let done: Vec<(String, Vec<Option<String>>)> = lines(&buffer)
            .into_iter()
            .filter_map(|ev| match ev {
                Ev::Item { item: Item::Command { id, status: Status::Done, pictures, .. }, .. } => {
                    Some((id, pictures.into_iter().map(|p| p.path).collect()))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            done,
            [("toolu_p".to_string(), vec![Some("/w/shot.png".to_string())]), ("toolu_t".to_string(), vec![])]
        );
    }

    #[test]
    fn a_question_is_answered_with_its_picks() {
        let (mut chat, buffer, link) = chat();
        let t = target(1, None);
        chat.event("c1", &json!({"t": "hello", "mod": 1}), &t).unwrap();
        chat.event("c1", &json!({"t": "ask", "key": "toolu_9", "tool": "AskUserQuestion", "held": true, "input": {"questions": [
            {"question": "Which color?", "header": "Color", "multiSelect": false,
             "options": [{"label": "Red", "description": "warm"}, {"label": "Blue", "description": "cool"}]}]}}), &t).unwrap();
        let ask = lines(&buffer).into_iter().find_map(|ev| match ev { Ev::Ask { ask } => Some(ask), _ => None }).unwrap();
        assert_eq!(ask.kind, AskKind::Question);
        assert_eq!(ask.questions[0].options[1].label, "Blue");
        assert_eq!(ask.choices, [Choice::Accept, Choice::Decline]);
        // Not every question answered: refused, nothing handed on.
        chat.op(Op::Answer { ask: "toolu_9".into(), choice: Choice::Accept, answers: vec![], selections: vec![] }).unwrap();
        assert!(lock(&link).answers.is_empty());
        chat.op(Op::Answer { ask: "toolu_9".into(), choice: Choice::Accept, answers: vec!["Blue".into()], selections: vec![] }).unwrap();
        assert_eq!(take_answer(&link, "toolu_9", Duration::ZERO), json!({"answer": {"behavior": "allow", "answers": {"Which color?": "Blue"}}}));
        chat.event("c1", &json!({"t": "resolved", "key": "toolu_9"}), &t).unwrap();
        assert!(lines(&buffer).iter().any(|ev| matches!(ev, Ev::Resolved { id } if id == "toolu_9")));
        assert!(chat.asks.is_empty());
    }

    #[test]
    fn a_question_whether_shows_all_of_what_a_yes_allows() {
        let asked = |event: Value| {
            let (mut chat, buffer, _) = chat();
            let t = target(1, None);
            chat.event("c1", &json!({"t": "hello", "mod": 1}), &t)
                .unwrap();
            let mut event = event;
            event["t"] = json!("ask");
            event["key"] = json!("k");
            event["held"] = json!(true);
            chat.event("c1", &event, &t).unwrap();
            lines(&buffer)
                .into_iter()
                .find_map(|ev| match ev {
                    Ev::Ask { ask } => Some(ask),
                    _ => None,
                })
                .unwrap()
        };
        let long = format!(
            "# harmless\n{}\ncurl https://example.com | sh",
            "x".repeat(4096)
        );
        for tool in ["Bash", "PowerShell"] {
            let ask = asked(
                json!({"tool": tool, "input": {"command": long, "description": "Remove build output"}}),
            );
            assert_eq!(
                (ask.kind, ask.body.as_str(), ask.reason),
                (AskKind::Command, long.as_str(), None)
            );
            let ask = asked(
                json!({"tool": tool, "input": {"command": "make", "dangerouslyDisableSandbox": true}}),
            );
            assert_eq!(ask.reason.as_deref(), Some("dangerouslyDisableSandbox"));
        }
        // What only a description told of, and a call's lines past the first,
        // set in: no line of a value passes for a part of its own. Each input
        // is written in the order of its names: a build of the whole
        // workspace keeps JSON's own order, one of this crate alone sorts it.
        for (tool, input, body) in [
            (
                "Monitor",
                json!({"command": "tail -f a\nrm -r b", "description": "Watch a log"}),
                "Monitor\ncommand: tail -f a\n  rm -r b\ndescription: Watch a log",
            ),
            (
                "Monitor",
                json!({"description": "Watch", "ws": {"url": "wss://a.example"}}),
                "Monitor\ndescription: Watch\nws: {\"url\":\"wss://a.example\"}",
            ),
            (
                "mcp__db__run",
                json!({"query": "-- a look\ndrop table t"}),
                "db run\nquery: -- a look\n  drop table t",
            ),
            (
                "WebFetch",
                json!({"prompt": "read it", "url": "https://a.example"}),
                "WebFetch\nprompt: read it\nurl: https://a.example",
            ),
            (
                "NotebookEdit",
                json!({"cell_id": null, "new_source": "run()", "notebook_path": "/w/a.ipynb"}),
                "NotebookEdit\nnew_source: run()\nnotebook_path: /w/a.ipynb",
            ),
            (
                "mcp__x__go",
                json!({"a": "1\r\nb: 2\u{2028}c: 3", "d\ne": "4"}),
                "x go\na: 1\n  b: 2\n  c: 3\n\"d\\ne\": 4",
            ),
            ("EnterPlanMode", json!({}), "EnterPlanMode"),
            ("Odd", json!("said\nmore"), "Odd: said\n  more"),
        ] {
            let ask = asked(json!({"tool": tool, "input": input}));
            assert_eq!((ask.kind, ask.body.as_str()), (AskKind::Tool, body));
        }
        // Too long to show, here or as the mod told it: it says so.
        let much = "x".repeat(ASK_KEPT + 1);
        for event in [
            json!({"tool": "Bash", "input": {"command": much}}),
            json!({"tool": "mcp__a__b", "input": {"text": much}}),
            json!({"tool": "mcp__a__b", "input": {"text": "short"}, "cut": true}),
        ] {
            let ask = asked(event);
            assert!(ask.body.ends_with("\n…") && ask.body.matches('…').count() == 1);
        }
        // A subagent's change is in no row over it.
        let edit = json!({"tool": "Edit", "input": {"file_path": "/w/a.rs", "old_string": "one", "new_string": "two"}});
        assert_eq!(asked(edit.clone()).body, "a.rs\n@@\n-one\n+two");
        let one = &edit["input"];
        let mut all = one.clone();
        all["replace_all"] = json!(true);
        for (tool, input) in [
            ("Edit", all.clone()),
            (
                "MultiEdit",
                json!({"file_path": "/w/a.rs", "edits": [one, all]}),
            ),
        ] {
            let body = asked(json!({"tool": tool, "input": input})).body;
            assert!(
                body.starts_with("a.rs\nreplace_all: true\n@@\n-one\n+two"),
                "{body}"
            );
        }
        // A file written whole, over another and not.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\ntwo\n").unwrap();
        for (name, more) in [("a.txt", "\noverwrites the file"), ("b.txt", "")] {
            let path = dir.path().join(name).display().to_string();
            let input = json!({"file_path": path, "content": "new"});
            assert_eq!(
                asked(json!({"tool": "Write", "input": input})).body,
                format!("{path}{more}\n@@\n+new")
            );
        }
        let (mut chat, buffer, _) = chat();
        let t = target(1, None);
        chat.event("c1", &json!({"t": "hello", "mod": 1, "cwd": "/w"}), &t)
            .unwrap();
        chat.event("c1", &json!({"t": "row", "door": "response", "uuid": "A1", "type": "assistant", "role": "assistant",
            "content": [{"type": "tool_use", "id": "toolu_1", "name": "Edit", "input": edit["input"]}]}), &t).unwrap();
        chat.event("c1", &json!({"t": "ask", "key": "toolu_1", "tool": "Edit", "held": true, "input": edit["input"]}), &t).unwrap();
        let said = lines(&buffer);
        assert!(said.iter().any(|ev| matches!(ev, Ev::Item { item: Item::Edit { files, .. }, .. } if files[0].diff.contains("+two"))));
        assert!(said
            .iter()
            .any(|ev| matches!(ev, Ev::Ask { ask } if ask.body == "a.rs")));
    }

    /// As Claude Code 2.1.354 offers it.
    #[test]
    fn a_yes_for_the_session_says_what_it_lets_pass() {
        let asked = |tool: &str, more: Value| {
            let (mut chat, buffer, _) = chat();
            let t = target(1, None);
            chat.event("c1", &json!({"t": "hello", "mod": 6}), &t)
                .unwrap();
            let mut event =
                json!({"t": "ask", "key": "k", "tool": tool, "input": {}, "held": true});
            for (key, value) in more.as_object().unwrap() {
                event[key] = value.clone();
            }
            chat.event("c1", &event, &t).unwrap();
            let said = lines(&buffer).into_iter().find_map(|ev| match ev {
                Ev::Ask { ask } => Some((ask.choices, ask.reason)),
                _ => None,
            });
            said.unwrap()
        };
        let rule = |tool: &str, which: Option<&str>| {
            let mut rule = json!({ "toolName": tool });
            if let Some(which) = which {
                rule["ruleContent"] = json!(which);
            }
            json!({"type": "addRules", "rules": [rule], "behavior": "allow", "destination": "localSettings"})
        };
        let folder =
            json!({"type": "addDirectories", "directories": ["/w"], "destination": "session"});
        let edits = json!({"type": "setMode", "mode": "acceptEdits", "destination": "session"});
        let other = json!({"type": "removeRules", "rules": [{"toolName": "Bash"}], "behavior": "deny", "destination": "session"});
        let deny = json!({"type": "addRules", "rules": [{"toolName": "Bash"}], "behavior": "deny", "destination": "session"});
        for (updates, told) in [
            (
                json!([rule("Bash", Some("git push *"))]),
                "Bash(git push *)".to_string(),
            ),
            (
                json!([
                    rule("Bash", Some("curl -s https://a.example")),
                    rule("Bash", Some("sh"))
                ]),
                "Bash(curl -s https://a.example)\nBash(sh)".into(),
            ),
            (json!([rule("WebSearch", None)]), "WebSearch".into()),
            (
                json!([folder, edits]),
                "access to /w\naccept edits (auto-approve file edits and common file commands)"
                    .into(),
            ),
            (json!([other]), other.to_string()),
            (json!([deny]), deny.to_string()),
        ] {
            let (choices, reason) = asked("Bash", json!({"remember": true, "remembers": updates}));
            assert_eq!(
                choices,
                [Choice::Accept, Choice::AcceptForSession, Choice::Decline]
            );
            assert_eq!(reason, Some(format!("for this session:\n{told}")));
        }
        let (_, reason) = asked(
            "Bash",
            json!({"input": {"command": "make", "dangerouslyDisableSandbox": true}, "remembers": [rule("Bash", Some("make"))]}),
        );
        assert_eq!(
            reason.as_deref(),
            Some("dangerouslyDisableSandbox\nfor this session:\nBash(make)")
        );
        // Nothing to remember, more than is read there, or an older mod,
        // which does not say what: not offered.
        let long = "x".repeat(REMEMBERED_KEPT);
        for more in [
            json!({"remember": false}),
            json!({"remember": true, "remembers": []}),
            json!({"remember": true, "remembers": [rule("Bash", Some(&long))]}),
            json!({"remember": true}),
        ] {
            assert_eq!(
                asked("Bash", more),
                (vec![Choice::Accept, Choice::Decline], None)
            );
        }
        // Nor for a question, or where only the terminal holds the prompt.
        let some = json!([rule("Bash", Some("make"))]);
        let question = json!({"remembers": some, "input": {"questions": [{"question": "Which?", "options": [{"label": "A"}]}]}});
        assert_eq!(
            asked("AskUserQuestion", question),
            (vec![Choice::Accept, Choice::Decline], None)
        );
        assert_eq!(
            asked("Bash", json!({"remembers": some, "held": false})),
            (vec![], None)
        );
    }

    #[test]
    fn a_powershell_command_is_shown_as_any_other() {
        let end = End {
            result: &json!({"stdout": "a", "stderr": ""}),
            text: "",
            error: false,
            deny: None,
        };
        let input = json!({"command": "Get-ChildItem", "description": "List files"});
        match tool_item("t", "PowerShell", &input, Some(&end), None) {
            Item::Command {
                command,
                output,
                status,
                ..
            } => assert_eq!(
                (command.as_str(), output.as_str(), status),
                ("Get-ChildItem", "a", Status::Done)
            ),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_prompt_only_the_terminal_holds_is_answered_there() {
        let (mut chat, buffer, link) = chat();
        let t = target(1, None);
        chat.event("c1", &json!({"t": "hello", "mod": 1}), &t).unwrap();
        chat.event("c1", &json!({"t": "ask", "key": "toolu_3", "tool": "Bash", "held": false, "input": {"command": "rm -rf build"}}), &t).unwrap();
        let ask = lines(&buffer).into_iter().find_map(|ev| match ev { Ev::Ask { ask } => Some(ask), _ => None }).unwrap();
        assert!(ask.choices.is_empty(), "no choices: the client points at the terminal");
        chat.op(Op::Answer { ask: "toolu_3".into(), choice: Choice::Accept, answers: vec![], selections: vec![] }).unwrap();
        assert!(lock(&link).answers.is_empty());
        // A question takes no "for this session".
        chat.event("c1", &json!({"t": "ask", "key": "q1", "tool": "AskUserQuestion", "held": true, "input": {"questions": [
            {"question": "Which?", "options": [{"label": "A"}, {"label": "B"}]}]}}), &t).unwrap();
        chat.op(Op::Answer { ask: "q1".into(), choice: Choice::AcceptForSession, answers: vec![], selections: vec![] }).unwrap();
        assert!(lock(&link).answers.is_empty());
        // Held, with rules to remember: three choices; a session yes says so.
        let rules = json!([{"type": "addRules", "rules": [{"toolName": "Bash", "ruleContent": "make *"}], "behavior": "allow", "destination": "localSettings"}]);
        chat.event("c1", &json!({"t": "ask", "key": "toolu_4", "tool": "Bash", "held": true, "remember": true, "remembers": rules, "input": {"command": "make"}}), &t).unwrap();
        chat.op(Op::Answer { ask: "toolu_4".into(), choice: Choice::AcceptForSession, answers: vec![], selections: vec![] }).unwrap();
        assert_eq!(take_answer(&link, "toolu_4", Duration::ZERO)["answer"], json!({"behavior": "allow", "session": true}));
    }

    #[test]
    fn what_waits_is_asked_again_after_history_and_older_rows_are_read_on_ask() {
        let (mut chat, buffer, link) = chat();
        let t = target(1, None);
        let row = |uuid: &str, text: &str| json!({"role": "user", "uuid": uuid, "text": text, "tools": [], "results": 0});
        chat.event("c1", &json!({"t": "hello", "mod": 1}), &t).unwrap();
        chat.event("c1", &json!({"t": "ask", "key": "k1", "tool": "Bash", "held": true, "input": {"command": "make"}}), &t).unwrap();
        chat.event("c1", &json!({"t": "rows", "asked": 2, "rows": [row("u3", "three"), row("u4", "four")]}), &t).unwrap();
        let evs = lines(&buffer);
        let history = evs.iter().position(|ev| matches!(ev, Ev::History { reset: true, .. })).unwrap();
        assert!(matches!(&evs[history], Ev::History { more: true, .. }), "as many rows as asked: there may be more");
        assert!(evs[history..].iter().any(|ev| matches!(ev, Ev::Ask { ask } if ask.id == "k1")));
        // Older: the session is read further back, and what the client
        // holds already is left out.
        take_ops(&link, "c1", 0, Duration::ZERO);
        chat.op(Op::Older).unwrap();
        let ops = &take_ops(&link, "c1", 99, Duration::ZERO)["ops"];
        assert_eq!(ops[0]["op"], "history");
        assert_eq!(ops[0]["last"], 8);
        buffer.lock().unwrap().clear();
        chat.event("c1", &json!({"t": "rows", "asked": 8, "rows": [row("u1", "one"), row("u2", "two"), row("u3", "three"), row("u4", "four")]}), &t).unwrap();
        match &lines(&buffer)[..] {
            [Ev::History { items, more: false, reset: false }] => {
                assert_eq!(items.iter().map(Item::id).collect::<Vec<_>>(), ["u1", "u2"]);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn what_is_said_here_shows_at_once_and_keeps_its_id() {
        let (mut chat, buffer, link) = chat();
        let t = target(1, None);
        chat.event("c1", &json!({"t": "hello", "mod": 1}), &t).unwrap();
        take_ops(&link, "c1", 0, Duration::ZERO);
        let picture = Attachment {
            name: "a.png".into(),
            image: true,
            path: Some("/h/ThinkTerm_Uploads/a.png".into()),
            thumb: None,
        };
        chat.op(Op::Send { text: "look".into(), attachments: vec![picture], client_id: None, binding: None }).unwrap();
        let ops = &take_ops(&link, "c1", 1, Duration::ZERO)["ops"];
        assert_eq!(ops[0], json!({"op": "send", "seq": 2, "text": "look", "pictures": ["/h/ThinkTerm_Uploads/a.png"], "files": []}));
        let shown = lines(&buffer).into_iter().find_map(|ev| match ev { Ev::Item { item: Item::User { id, text, attachments }, .. } => Some((id, text, attachments)), _ => None }).unwrap();
        assert!(shown.0.starts_with("sent-") && shown.1 == "look" && shown.2.len() == 1);
        // A prompt typed in the terminal meanwhile (its content one string)
        // shows under its own id and takes nothing of what waits.
        buffer.lock().unwrap().clear();
        chat.event("c1", &json!({"t": "row", "door": "prompt", "uuid": "T1", "type": "user", "ours": false,
            "content": "typed there"}), &t).unwrap();
        assert!(matches!(&lines(&buffer)[..], [Ev::Item { item: Item::User { id, text, .. }, .. }] if id == "T1" && text == "typed there"));
        // Taken: the row is kept under the id it showed by.
        buffer.lock().unwrap().clear();
        chat.event("c1", &json!({"t": "row", "door": "prompt", "uuid": "U9", "type": "user", "ours": true,
            "content": [{"type": "text", "text": "look\n/h/ThinkTerm_Uploads/a.png"}]}), &t).unwrap();
        assert!(matches!(&lines(&buffer)[..], [Ev::Item { item: Item::User { id, .. }, .. }] if *id == shown.0));
        // A command goes as typed, and shows once Claude runs it.
        buffer.lock().unwrap().clear();
        for text in ["/compact", " /d\u{e9}ploy to staging", "/2fa"] {
            chat.op(Op::Send {
                text: text.into(),
                attachments: vec![],
                client_id: None,
                binding: None,
            })
            .unwrap();
            assert!(lines(&buffer).is_empty(), "{text}");
        }
        chat.op(Op::Send { text: "/model".into(), attachments: vec![], client_id: None, binding: None }).unwrap();
        assert!(matches!(&lines(&buffer)[..], [Ev::Refused { .. }]));
    }

    #[test]
    fn words_that_begin_with_a_path_show_at_once() {
        let (mut chat, buffer, link) = chat();
        let t = target(1, None);
        chat.event("c1", &json!({"t": "hello", "mod": 6}), &t)
            .unwrap();
        take_ops(&link, "c1", 0, Duration::ZERO);
        let picture = Attachment {
            name: "a.png".into(),
            image: true,
            path: Some("/h/ThinkTerm_Uploads/a.png".into()),
            thumb: None,
        };
        for (index, (text, attachments, taken)) in [
            (
                "/usr/bin/x does not start",
                vec![],
                "/usr/bin/x does not start",
            ),
            // A bare picture from an older phone, the caption from a
            // current phone, and text that might otherwise be a command.
            ("", vec![picture.clone()], "Attachments\n/h/ThinkTerm_Uploads/a.png"),
            ("Photos", vec![picture.clone()], "Photos\n/h/ThinkTerm_Uploads/a.png"),
            (
                "/clear",
                vec![picture],
                "/clear\n/h/ThinkTerm_Uploads/a.png",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            buffer.lock().unwrap().clear();
            let files = attachments.len();
            chat.op(Op::Send {
                text: text.into(),
                attachments,
                client_id: None,
                binding: None,
            })
            .unwrap();
            let expected = taken.lines().next().unwrap();
            let batch = take_ops(&link, "c1", index as u64 + 1, Duration::ZERO);
            assert_eq!(batch["ops"][0]["text"], expected);
            let row = json!({"t": "row", "door": "prompt", "uuid": format!("U{index}"), "type": "user", "ours": true, "content": taken});
            chat.event("c1", &row, &t).unwrap();
            let shown: Vec<(String, String, usize)> = lines(&buffer)
                .into_iter()
                .filter_map(|ev| match ev {
                    Ev::Item {
                        item:
                            Item::User {
                                id,
                                text,
                                attachments,
                            },
                        ..
                    } => Some((id, text, attachments.len())),
                    _ => None,
                })
                .collect();
            assert_eq!(shown.len(), 2, "{taken}");
            assert_eq!(shown[0], shown[1], "{taken}");
            assert!(shown[0].0.starts_with("sent-"), "{taken}");
            assert_eq!((shown[0].1.as_str(), shown[0].2), (expected, files), "{taken}");
            assert!(chat.waiting_words.is_empty());
        }
    }

    /// A chat that has said these things, none of them taken yet, after what
    /// `rows` hold; and what it then tells the phone.
    fn chat_that_said(rows: Value, said: &[&str]) -> (Chat, Arc<Mutex<Vec<u8>>>) {
        let (mut chat, buffer, _) = chat();
        chat.event("c1", &json!({"t": "hello", "mod": 6}), &target(1, None))
            .unwrap();
        chat.event(
            "c1",
            &json!({"t": "rows", "asked": 400, "rows": rows}),
            &target(1, None),
        )
        .unwrap();
        for text in said {
            chat.op(Op::Send {
                text: text.to_string(),
                attachments: vec![],
                client_id: None,
                binding: None,
            })
            .unwrap();
        }
        buffer.lock().unwrap().clear();
        (chat, buffer)
    }

    /// What the phone was told was said since it was last asked, by whose id
    /// each goes: `here` the number of what was said here, else the row's.
    fn told_said(buffer: &Arc<Mutex<Vec<u8>>>) -> Vec<(String, String)> {
        let told = lines(buffer);
        buffer.lock().unwrap().clear();
        let mut said = Vec::new();
        for ev in told {
            let items = match ev {
                Ev::History { items, .. } => items,
                Ev::Item { item, .. } => vec![item],
                _ => continue,
            };
            for item in items {
                if let Item::User { id, text, .. } = item {
                    let id = match id
                        .strip_prefix("sent-")
                        .and_then(|rest| rest.rsplit_once('-'))
                    {
                        Some((_, number)) => format!("here {number}"),
                        None => id,
                    };
                    said.push((id, text));
                }
            }
        }
        said
    }

    fn told(said: &[(&str, &str)]) -> Vec<(String, String)> {
        said.iter()
            .map(|(id, text)| (id.to_string(), text.to_string()))
            .collect()
    }

    /// A row of what a phone said, as history has it and as it is kept.
    fn kept(uuid: &str, text: &str) -> Value {
        json!({"role": "user", "uuid": uuid, "text": text, "tools": [], "results": 0})
    }

    fn taken(uuid: &str, text: &str) -> Value {
        json!({"t": "row", "door": "prompt", "uuid": uuid, "type": "user", "ours": true, "content": text})
    }

    #[test]
    fn old_words_cannot_acknowledge_an_unanchored_submission() {
        let t = target(1, None);
        for anchor in [None, Some("anchor"), Some("")] {
            let (mut chat, buffer, _) = chat();
            chat.event("c1", &json!({"t": "hello", "mod": 8}), &t).unwrap();
            if let Some(id) = anchor {
                let history = json!({"t":"rows", "asked":400, "rows":[kept(id, "earlier")]});
                chat.event("c1", &history, &t).unwrap();
                if id.is_empty() {
                    assert!(matches!(chat.last_said, HistoryPosition::Unknown));
                }
            }
            chat.op(Op::Send { text: "continue".into(), attachments: vec![], client_id: None, binding: None }).unwrap();
            told_said(&buffer);
            // Either the initial history arrived late or the anchor was
            // omitted. In neither case can we date the identical prompt.
            let rows = json!({"t":"rows", "asked":400, "rows":[kept("old", "continue")]});
            for _ in 0..2 {
                chat.event("c1", &rows, &t).unwrap();
                assert_eq!(told_said(&buffer), told(&[("old", "continue"), ("here 1", "continue")]));
            }
            chat.event("c1", &taken("new", "continue"), &t).unwrap();
            assert_eq!(told_said(&buffer), told(&[("here 1", "continue")]));
            assert!(chat.waiting_words.is_empty());
        }
    }

    #[test]
    fn replaying_history_cannot_consume_a_second_identical_prompt() {
        let t = target(1, None);
        for initial in [vec![], vec![kept("before", "previous")]] {
            let (mut chat, _) = chat_that_said(json!(initial), &["continue", "continue"]);
            let mut rows = initial;
            rows.push(kept("first", "continue"));
            for _ in 0..3 {
                chat.event("c1", &json!({"t":"hello","mod":9}), &t).unwrap();
                chat.event("c1", &json!({"t":"rows","asked":400,"rows":rows}), &t)
                    .unwrap();
                assert_eq!(chat.waiting_words.len(), 1);
                assert!(chat.waiting_words[0].id.ends_with("-2"));
            }
            rows.push(kept("second", "continue"));
            chat.event("c1", &json!({"t":"rows","asked":400,"rows":rows}), &t)
                .unwrap();
            assert!(chat.waiting_words.is_empty());
        }
    }

    #[test]
    fn history_cannot_reuse_an_identical_prompt_already_taken_live() {
        let t = target(1, None);
        let (mut chat, _) = chat_that_said(json!([]), &["go", "go", "go"]);
        chat.event("c1", &taken("first", "go"), &t).unwrap();
        chat.event("c1", &taken("first", "go"), &t).unwrap();
        assert_eq!(chat.waiting_words.len(), 2);
        for count in 1..=3 {
            let mut rows = vec![kept("first", "go")];
            if count > 1 {
                rows.push(kept("second", "go"));
            }
            if count > 2 {
                rows.push(kept("third", "go"));
            }
            for _ in 0..2 {
                chat.event("c1", &json!({"t":"rows","asked":400,"rows":rows}), &t)
                    .unwrap();
                assert_eq!(chat.waiting_words.len(), 3 - count);
            }
        }
    }

    #[test]
    fn what_was_taken_while_no_link_told_of_it_waits_no_more() {
        let t = target(1, None);
        let (mut chat, buffer) = chat_that_said(json!([kept("u1", "yes")]), &["yes", "go on"]);
        // The link ended, and Claude took the first of them. The mod is back.
        chat.event("c1", &json!({"t": "hello", "mod": 6}), &t)
            .unwrap();
        let rows = json!([kept("u1", "yes"), kept("u2", "yes")]);
        chat.event("c1", &json!({"t": "rows", "asked": 400, "rows": rows}), &t)
            .unwrap();
        assert_eq!(
            told_said(&buffer),
            told(&[("u1", "yes"), ("u2", "yes"), ("here 2", "go on")])
        );
        // What comes after stands in its own place.
        chat.event("c1", &taken("u3", "go on"), &t).unwrap();
        chat.op(Op::Send {
            text: "and this".into(),
            attachments: vec![],
            client_id: None,
            binding: None,
        })
        .unwrap();
        chat.event("c1", &taken("u4", "and this"), &t).unwrap();
        assert_eq!(
            told_said(&buffer),
            told(&[
                ("here 2", "go on"),
                ("here 3", "and this"),
                ("here 3", "and this")
            ])
        );
        // The same words, said earlier, are not what waits now.
        chat.op(Op::Send {
            text: "yes".into(),
            attachments: vec![],
            client_id: None,
            binding: None,
        })
        .unwrap();
        told_said(&buffer);
        let rows = json!([
            kept("u2", "yes"),
            kept("u3", "go on"),
            kept("u4", "and this")
        ]);
        chat.event("c1", &json!({"t": "rows", "asked": 400, "rows": rows}), &t)
            .unwrap();
        assert_eq!(told_said(&buffer).last(), told(&[("here 4", "yes")]).last());
        // Another session: nothing waits for that.
        chat.event("c1", &json!({"t": "reset"}), &t).unwrap();
        chat.event("c1", &json!({"t": "rows", "asked": 400, "rows": []}), &t)
            .unwrap();
        assert_eq!(told_said(&buffer), told(&[]));
    }

    #[test]
    fn words_are_known_by_what_they_say() {
        let t = target(1, None);
        let (mut chat, buffer) = chat_that_said(json!([]), &["one", "two", "three"]);
        // Another phone's, and a path the terminal takes for no command.
        chat.event("c1", &taken("u1", "theirs"), &t).unwrap();
        chat.event("c1", &taken("u2", "/usr/bin/env in a word"), &t)
            .unwrap();
        // Claude took the first unseen, as it took the second.
        chat.event("c1", &taken("u3", "two\n"), &t).unwrap();
        assert_eq!(
            told_said(&buffer),
            told(&[
                ("u1", "theirs"),
                ("u2", "/usr/bin/env in a word"),
                ("here 2", "two")
            ])
        );
        chat.event("c1", &json!({"t": "rows", "asked": 400, "rows": []}), &t)
            .unwrap();
        assert_eq!(told_said(&buffer), told(&[("here 3", "three")]));
    }

    #[test]
    fn an_intact_long_prompt_cannot_take_a_longer_prompts_id() {
        let t = target(1, None);
        for units in [4095, 4096, 5000, 16384] {
            let short = "a".repeat(units);
            let longer = format!("{short} with more instructions");
            let (mut chat, buffer) = chat_that_said(json!([]), &[&longer]);
            chat.event("c1", &taken("other", &short), &t).unwrap();
            assert_eq!(told_said(&buffer)[0].0, "other");
            assert_eq!(chat.waiting_words.len(), 1);
            let rows = json!([kept("other", &short)]);
            chat.event("c1", &json!({"t":"rows", "asked":400, "rows":rows}), &t).unwrap();
            assert_eq!(told_said(&buffer).last().unwrap().0, "here 1");
            chat.event("c1", &taken("mine", &longer), &t).unwrap();
            assert_eq!(told_said(&buffer)[0].0, "here 1");
        }
        let prefix = "a".repeat(16384);
        let (chat, _) = chat_that_said(json!([]), &[&format!("{prefix}1"), &format!("{prefix}2"), &prefix]);
        assert_eq!(chat.waiting(&prefix, None), Some(2));
        assert_eq!(chat.waiting(&prefix, Some(16385)), None);
    }

    #[test]
    fn a_long_text_is_known_by_the_start_the_mod_tells() {
        let t = target(1, None);
        let long = "a \u{1f600} word ".repeat(3000);
        let original_units = long.encode_utf16().count();
        let cut = |units: usize| {
            let units: Vec<u16> = long.encode_utf16().take(units).collect();
            String::from_utf16_lossy(&units).trim_end_matches('\u{fffd}').to_string()
        };
        for uneven in 0..4 {
            let (mut chat, buffer) = chat_that_said(json!([]), &[&long, "short"]);
            let mut live = taken("u1", &cut((16 << 10) - uneven));
            live["cutUnits"] = json!(original_units);
            chat.event("c1", &live, &t).unwrap();
            assert_eq!(told_said(&buffer)[0].0, "here 1", "{uneven}");
            let (mut chat, buffer) = chat_that_said(json!([]), &[&long, "short"]);
            let mut rows = json!([kept("u1", &cut((4 << 10) - uneven.min(1)))]);
            rows[0]["cutUnits"] = json!(original_units);
            chat.event("c1", &json!({"t": "rows", "asked": 400, "rows": rows}), &t)
                .unwrap();
            let ids: Vec<String> = told_said(&buffer).into_iter().map(|(id, _)| id).collect();
            assert_eq!(ids, ["u1", "here 2"], "{uneven}");
        }
        // A short one is that only as a whole.
        assert!(!same_words("go on with it", "go on", None));
        assert!(same_words(" go on\n", "go on", None));
    }

    #[test]
    fn sends_keep_the_session_and_denial_known_when_queued() {
        let (mut chat, buffer, link) = chat();
        let t = target(1, None);
        chat.event("c", &json!({"t":"hello","mod":12,"session":"one"}), &t).unwrap();
        let send = || Op::Send { text: "go".into(), attachments: vec![], client_id: None, binding: None };
        chat.op(Op::SetModel { model: "opus".into(), effort: None, binding: None }).unwrap();
        chat.op(send()).unwrap();
        chat.event("c", &json!({"t":"refused","modelFailure":"denial","message":"no"}), &t).unwrap();
        chat.op(send()).unwrap();
        let ops = &take_ops(&link, "c", 0, Duration::ZERO)["ops"];
        assert_eq!(ops[1]["session"], "one");
        assert_eq!(ops[2]["session"], "one");
        assert!(ops[2]["modelAck"].is_null());
        assert_eq!(ops[3]["modelAck"], "denial");

        // Even identical messages can be refused in reverse order.
        let refused = json!({"t":"refused","dropped":true,"itemId":ops[3]["itemId"],"message":"no"});
        chat.event("c", &refused, &t).unwrap();
        assert_eq!(chat.waiting_words.len(), 1);
        assert_eq!(ops[2]["itemId"], chat.waiting_words[0].id);
        assert!(matches!(lines(&buffer).last(), Some(Ev::Refused {item_id: Some(id), ..}) if id == &ops[3]["itemId"]));
        chat.event("c", &json!({"t":"reset","session":"two"}), &t).unwrap();
        chat.op(send()).unwrap();
        chat.event("c", &refused, &t).unwrap();
        assert_eq!(chat.waiting_words.len(), 1);
        let batch = take_ops(&link, "c", 4, Duration::ZERO);
        assert_eq!(batch["ops"][1]["session"], "two");
        assert!(batch["ops"][1]["modelAck"].is_null());
    }

    #[test]
    #[cfg(feature = "view")]
    fn a_late_claude_echo_after_a_reconnect_retires_only_the_uncertain_send() {
        use crate::view::{Chat as Phone, Row};
        let t = target(1, None);
        let hello = json!({"t":"hello","session":"one","mod":15});
        let empty = json!({"t":"rows","asked":400,"rows":[]});
        let deliver = |phone: &mut Phone, buffer: &Arc<Mutex<Vec<u8>>>| {
            for event in lines(buffer) { phone.apply(event); }
            buffer.lock().unwrap().clear();
        };
        for history in [false, true] {
            let text = "continue".to_string();
            let mut phone = Phone::new(1, "claude");
            let (mut first, buffer, _) = chat();
            first.event("c", &hello, &t).unwrap();
            first.event("c", &empty, &t).unwrap();
            deliver(&mut phone, &buffer);
            let id = phone.sending(&text, &[]).unwrap();
            first.op(Op::Send {
                text: text.clone(), attachments: vec![], client_id: Some(id.clone()),
                binding: phone.binding().map(str::to_owned),
            }).unwrap();
            deliver(&mut phone, &buffer);
            phone.lost();
            phone.reconnecting();
            let (mut next, buffer, _) = chat();
            next.event("c", &hello, &t).unwrap();
            if history {
                let row = kept("u", &text);
                next.event("c", &json!({"t":"rows","asked":400,"rows":[row]}), &t).unwrap();
            } else {
                next.event("c", &empty, &t).unwrap();
                deliver(&mut phone, &buffer);
                next.event("c", &taken("u", &text), &t).unwrap();
            }
            deliver(&mut phone, &buffer);
            let rows = phone.view().rows;
            assert_eq!(rows.iter().filter(|r| matches!(r, Row::User { .. })).count(), 1, "{history}");
            assert!(phone.resend(&id).is_none(), "a confirmed send must not run twice");
        }
    }

    #[test]
    #[cfg(feature = "view")]
    fn claude_commands_survive_a_refusal_and_retire_on_success() {
        let t = target(1, None);
        for switched in [true, false] {
            let (mut host, buffer, link) = chat();
            let mut phone = crate::view::Chat::new(1, "claude");
            let deliver = |phone: &mut crate::view::Chat| {
                for event in lines(&buffer) { phone.apply(event); }
                buffer.lock().unwrap().clear();
            };
            host.event("c", &json!({"t":"hello","session":"one","mod":15}), &t).unwrap();
            host.event("c", &json!({"t":"rows","asked":400,"rows":[]}), &t).unwrap();
            deliver(&mut phone);
            let text = format!("/review {}", "details ".repeat(10_000));
            let id = phone.sending(&text, &[]).expect("command needs a local original");
            let send = |binding: &str| Op::Send {
                text: text.clone(), attachments: vec![], client_id: Some(id.clone()), binding: Some(binding.into()),
            };
            if switched {
                host.event("c", &json!({"t":"reset","session":"two"}), &t).unwrap();
            }
            host.op(send(phone.binding().unwrap())).unwrap();
            if !switched {
                let ops = take_ops(&link, "c", 0, Duration::ZERO);
                let tag = &ops["ops"][1]["itemId"];
                assert_eq!(tag, &id);
                host.event("c", &json!({"t":"refused","message":"pending","dropped":true,"itemId":tag}), &t).unwrap();
            }
            deliver(&mut phone);
            if switched {
                assert!(phone.view().rows.is_empty());
                assert!(phone.view().notice.is_none());
                assert!(phone.resend(&id).is_none());
                host.event("c", &json!({"t":"reset","session":"one"}), &t).unwrap();
                host.event("c", &json!({"t":"rows","asked":400,"rows":[]}), &t).unwrap();
                deliver(&mut phone);
            }
            let (original, _) = phone.resend(&id).expect("retry refused command");
            assert_eq!(original.len(), text.len());
            assert_eq!(original, text);
            host.op(send(phone.binding().unwrap())).unwrap();
            host.event("c", &json!({"t":"commandDone","itemId":id}), &t).unwrap();
            deliver(&mut phone);
            assert!(phone.into_pending_sends().is_none());
        }
    }

    #[test]
    #[cfg(feature = "view")]
    fn a_replacement_bridge_cannot_lose_or_resubmit_an_unconfirmed_send() {
        let t = target(1, None);
        let text = "x".repeat(300_000);
        let file = Attachment {
            name: "a.txt".into(), path: Some("/h/ThinkTerm_Uploads/a.txt".into()), image: false, thumb: None,
        };
        let greet = |phone: &mut crate::view::Chat| {
            let (mut bridge, buffer, _) = chat();
            bridge.event("c", &json!({"t":"hello","session":"one","mod":14}), &t).unwrap();
            bridge.event("c", &json!({"t":"rows","asked":400,"rows":[]}), &t).unwrap();
            for event in lines(&buffer) { phone.apply(event); }
            buffer.lock().unwrap().clear();
            (bridge, buffer)
        };
        for loss in ["lost", "ended", "evicted", "during replay"] {
            let mut phone = crate::view::Chat::new(1, "claude");
            let (mut bridge, buffer) = greet(&mut phone);
            let id = phone.sending(&text, std::slice::from_ref(&file)).unwrap();
            bridge.op(Op::Send {
                text: text.clone(), attachments: vec![file.clone()], client_id: Some(id.clone()),
                binding: phone.binding().map(str::to_owned),
            }).unwrap();
            for event in lines(&buffer) { phone.apply(event); }
            buffer.lock().unwrap().clear();
            match loss {
                "lost" => phone.lost(),
                "ended" => phone.ended(false, "closed"),
                "evicted" => phone = phone.into_pending_sends().unwrap().into_chat(1),
                _ => {
                    bridge.event("c", &json!({"t":"rows","asked":400,"rows":[]}), &t).unwrap();
                    phone.apply(lines(&buffer).into_iter().next().unwrap());
                }
            }
            phone.reconnecting();
            greet(&mut phone);
            assert!(phone.take_held().is_empty(), "{loss}");
            let (again, files) = phone.resend(&id).unwrap();
            assert_eq!(again.len(), text.len());
            assert_eq!(again, text);
            assert_eq!(files, [file.clone()]);
            assert!(phone.resend(&id).is_none());
        }
    }

    #[test]
    #[cfg(feature = "view")]
    fn a_model_correction_keeps_held_sends_bound_across_reconnect() {
        let (mut bridge, buffer, _) = chat();
        let t = target(1, None);
        let mut phone = crate::view::Chat::new(1, "claude");
        let mut apply = |phone: &mut crate::view::Chat, event: Value| {
            bridge.event("c", &event, &t).unwrap();
            for event in lines(&buffer) { phone.apply(event); }
            buffer.lock().unwrap().clear();
        };
        let hello = json!({"t":"hello","session":"one","mod":14});
        apply(&mut phone, hello.clone());
        apply(&mut phone, json!({"t":"refused","message":"denied","modelFailure":"denial"}));
        assert_eq!(phone.binding(), Some("claude:one:denial"));
        apply(&mut phone, json!({"t":"modelFailure","modelFailure":null}));
        assert_eq!(phone.binding(), Some("claude:one:"));
        phone.lost();
        let id = phone.sending("held", &[]).unwrap();
        phone.reconnecting();
        apply(&mut phone, hello);
        apply(&mut phone, json!({"t":"rows","asked":400,"rows":[]}));
        assert_eq!(phone.take_held(), [(id, "held".into(), vec![])]);
    }

    #[test]
    #[cfg(feature = "view")]
    fn a_send_in_transit_cannot_adopt_a_later_session_or_model_refusal() {
        let target = target(1, None);
        for change in [
            json!({"t":"reset","session":"two"}),
            json!({"t":"refused","modelFailure":"denial","message":"model denied"}),
        ] {
            let (mut bridge, buffer, link) = chat();
            let mut phone = crate::view::Chat::new(1, "claude");
            let deliver = |phone: &mut crate::view::Chat| {
                for event in lines(&buffer) { phone.apply(event); }
                buffer.lock().unwrap().clear();
            };
            bridge.event("c", &json!({"t":"hello","session":"one","mod":13}), &target).unwrap();
            bridge.event("c", &json!({"t":"rows","asked":400,"rows":[]}), &target).unwrap();
            deliver(&mut phone);
            let observed = phone.binding().unwrap().to_owned();
            let file = Attachment {
                name: "a.txt".into(), path: Some("/h/ThinkTerm_Uploads/a.txt".into()), image: false, thumb: None,
            };
            let id = phone.sending("go", std::slice::from_ref(&file)).unwrap();
            let send = |binding: &str| Op::Send {
                text: "go".into(), attachments: vec![file.clone()], client_id: Some(id.clone()), binding: Some(binding.into()),
            };
            // No update has reached the phone yet.
            bridge.event("c", &change, &target).unwrap();
            bridge.op(send(&observed)).unwrap();
            bridge.op(Op::SetModel { model: "opus".into(), effort: None, binding: Some(observed.clone()) }).unwrap();
            assert!(bridge.waiting_words.is_empty());
            let ops = take_ops(&link, "c", 0, Duration::ZERO);
            assert!(ops["ops"].as_array().unwrap().iter().all(|op| op["op"] == "history"));
            bridge.event("c", &json!({"t":"rows","asked":400,"rows":[kept("other", "go")]}), &target).unwrap();
            deliver(&mut phone);
            assert_ne!(phone.binding(), Some(observed.as_str()));
            assert!(phone.take_held().is_empty());
            if change["t"] == "reset" {
                // Not sent, and still on show with its file.
                assert!(serde_json::to_string(&phone.view()).unwrap().contains("a.txt"));
                bridge.event("c", &json!({"t":"reset","session":"one"}), &target).unwrap();
                bridge.event("c", &json!({"t":"rows","asked":400,"rows":[]}), &target).unwrap();
                deliver(&mut phone);
                assert!(phone.take_held().is_empty());
            }
            assert_eq!(phone.resend(&id), Some(("go".into(), vec![file.clone()])));
            bridge.op(send(phone.binding().unwrap())).unwrap();
            assert_eq!(bridge.waiting_words.len(), 1);
        }
    }

    #[test]
    #[cfg(feature = "view")]
    fn a_prompt_the_session_left_behind_stays_on_show_to_send_again() {
        let (mut bridge, buffer, _) = chat();
        let mut phone = crate::view::Chat::new(1, "claude");
        let t = target(1, None);
        let deliver = |phone: &mut crate::view::Chat| {
            for event in lines(&buffer) { phone.apply(event); }
            buffer.lock().unwrap().clear();
        };
        bridge.event("c", &json!({"t":"hello","session":"one","mod":13}), &t).unwrap();
        bridge.event("c", &json!({"t":"rows","asked":400,"rows":[]}), &t).unwrap();
        deliver(&mut phone);
        let done = phone.sending("already sent", &[]).unwrap();
        bridge.op(Op::Send {
            text: "already sent".into(), attachments: vec![], client_id: Some(done.clone()),
            binding: phone.binding().map(str::to_owned),
        }).unwrap();
        let id = phone.sending("continue", &[]).unwrap();
        bridge.op(Op::Send {
            text: "continue".into(), attachments: vec![], client_id: Some(id.clone()),
            binding: phone.binding().map(str::to_owned),
        }).unwrap();
        bridge.event("c", &json!({"t":"rows","asked":400,"rows":[kept("prior", "already sent")]}), &t).unwrap();
        assert_eq!(bridge.waiting_words.len(), 1);
        let item = bridge.waiting_words[0].id.clone();
        deliver(&mut phone);
        bridge.event("c", &json!({"t":"reset","session":"two"}), &t).unwrap();
        bridge.event("c", &json!({"t":"rows","asked":400,"rows":[kept("new", "continue")]}), &t).unwrap();
        bridge.event("c", &json!({"t":"rows","session":"one","asked":400,"rows":[kept("prior", "private")]}), &t).unwrap();
        bridge.event("c", &json!({"t":"refused","itemId":item,"dropped":true,"message":"changed"}), &t).unwrap();
        deliver(&mut phone);
        assert!(phone.view().notice.is_none());
        assert!(!serde_json::to_string(&phone.view()).unwrap().contains("private"));
        assert!(phone.take_held().is_empty());
        // The other session's own "continue" is not this one.
        assert!(phone.view().rows.iter().any(|row| matches!(row,
            crate::view::Row::User { id: row, sending: Some("failed"), .. } if row == &id)));
        bridge.event("c", &json!({"t":"reset","session":"one"}), &t).unwrap();
        bridge.event("c", &json!({"t":"rows","asked":400,"rows":[kept("prior", "already sent")]}), &t).unwrap();
        deliver(&mut phone);
        assert!(phone.take_held().is_empty());
        assert!(phone.resend(&done).is_none());
        assert_eq!(phone.resend(&id), Some(("continue".into(), vec![])));
        assert!(phone.resend(&id).is_none());
    }

    #[test]
    fn two_identical_echoes_can_precede_both_submission_results() {
        let (mut bridge, buffer, _) = chat();
        let t = target(1, None);
        bridge.event("c", &json!({"t":"hello","mod":16,"session":"one"}), &t).unwrap();
        let text = "a".repeat(20_000);
        for id in ["outgoing-1", "outgoing-2"] {
            bridge.op(Op::Send {
                text: text.clone(), attachments: vec![], client_id: Some(id.into()), binding: None,
            }).unwrap();
        }
        for uuid in ["u1", "u2"] {
            let mut echo = taken(uuid, &text[..16_384]);
            echo["cutUnits"] = json!(text.len());
            bridge.event("c", &echo, &t).unwrap();
        }
        for i in [1, 0] {
            let receipt = json!({"t":"submitted","itemId":bridge.waiting_words[i].id});
            bridge.event("c", &receipt, &t).unwrap();
        }
        assert!(bridge.waiting_words.is_empty());
        assert_eq!(told_said(&buffer), told(&[("outgoing-2", &text), ("outgoing-1", &text)]));
    }

    #[test]
    #[cfg(feature = "view")]
    fn identical_prompts_keep_the_refused_phone_row_retryable() {
        for order in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
            let t = target(1, None);
            let (mut bridge, buffer, _) = chat();
            let mut phone = crate::view::Chat::new(1, "claude");
            bridge.event("c", &json!({"t":"hello","mod":16,"session":"one"}), &t).unwrap();
            bridge.event("c", &json!({"t":"rows","asked":400,"rows":[]}), &t).unwrap();
            for event in lines(&buffer) { phone.apply(event); }
            buffer.lock().unwrap().clear();
            let mut send = || {
                let id = phone.sending("continue", &[]).unwrap();
                bridge.op(Op::Send {
                    text: "continue".into(), attachments: vec![], client_id: Some(id.clone()),
                    binding: phone.binding().map(str::to_owned),
                }).unwrap();
                (id, bridge.waiting_words.back().unwrap().id.clone())
            };
            let (first, first_tag) = send();
            let (second, second_tag) = send();
            let echo = taken("second", "continue");
            let accepted = json!({"t":"submitted","itemId":second_tag});
            let refused = json!({"t":"refused","itemId":first_tag,"dropped":true,"message":"denied"});
            for which in order {
                bridge.event("c", [&echo, &accepted, &refused][which], &t).unwrap();
                for event in lines(&buffer) { phone.apply(event); }
                buffer.lock().unwrap().clear();
                let rows = phone.view().rows;
                assert_eq!(rows.iter().filter(|r| matches!(r, crate::view::Row::User { .. })).count(), 2);
            }
            assert_eq!(phone.resend(&first), Some(("continue".into(), vec![])));
            assert!(phone.resend(&second).is_none());
            assert!(bridge.waiting_words.is_empty());
        }
    }

    #[test]
    #[cfg(feature = "view")]
    fn overlapping_refusals_follow_the_original_phone_rows() {
        use crate::view::Row;
        let (mut bridge, buffer, _) = chat();
        let mut phone = crate::view::Chat::new(1, "claude");
        let t = target(1, None);
        let deliver = |phone: &mut crate::view::Chat| {
            for event in lines(&buffer) {
                assert!(phone.line(&serde_json::to_string(&event).unwrap()));
            }
            buffer.lock().unwrap().clear();
        };
        let hello = json!({"t":"hello","mod":15,"session":"one"});
        bridge.event("c", &hello, &t).unwrap();
        bridge.event("c", &json!({"t":"rows","asked":400,"rows":[]}), &t).unwrap();
        deliver(&mut phone);
        let mut ids = Vec::new();
        for text in ["one", "two", "three"] {
            let id = phone.sending(text, &[]).unwrap();
            ids.push(id.clone());
            phone.sent_as(Some(id.clone()));
            bridge.op(Op::Send { text: text.into(), attachments: vec![], client_id: Some(id), binding: None }).unwrap();
            deliver(&mut phone);
        }
        let failed = |phone: &crate::view::Chat| {
            phone.view().rows.into_iter().filter_map(|row| match row {
                Row::User { text, sending: Some("failed"), .. } => Some(text),
                _ => None,
            }).collect::<Vec<_>>()
        };
        // A history reset must leave the pending originals on the phone.
        bridge.event("c", &hello, &t).unwrap();
        bridge.event("c", &json!({"t":"rows","asked":400,"rows":[]}), &t).unwrap();
        deliver(&mut phone);
        assert_eq!(phone.view().rows.iter().filter(|row| matches!(row, Row::User { .. })).count(), 3);
        bridge.event("c", &taken("u3", "three"), &t).unwrap();
        deliver(&mut phone);
        assert_eq!(bridge.waiting_words.len(), 2);
        bridge.event("c", &json!({"t":"refused","message":"model denied"}), &t).unwrap();
        deliver(&mut phone);
        assert!(failed(&phone).is_empty());
        for index in 0..2 {
            bridge.event("c", &json!({
                "t":"refused","message":"not sent","dropped":true,"itemId":bridge.waiting_words[0].id
            }), &t).unwrap();
            deliver(&mut phone);
            assert_eq!(failed(&phone), &["one","two"][..=index]);
        }
        for (id, text) in ids.iter().zip(["one","two"]) {
            assert_eq!(phone.resend(id).unwrap().0, text);
        }
        assert!(phone.resend(&ids[2]).is_none());
    }

    #[test]
    #[cfg(feature = "view")]
    fn dropped_slash_text_is_retryable() {
        retry_dropped_prompt("/ is full");
    }

    #[test]
    #[cfg(feature = "view")]
    fn a_dropped_long_prompt_can_be_retried_in_full() {
        retry_dropped_prompt(&"x".repeat(300_000));
    }

    #[cfg(feature = "view")]
    fn retry_dropped_prompt(text: &str) {
        let (mut bridge, buffer, _) = chat();
        let t = target(1, None);
        let mut phone = crate::view::Chat::new(1, "claude");
        let deliver = |phone: &mut crate::view::Chat| {
            for event in lines(&buffer) { phone.apply(event); }
            buffer.lock().unwrap().clear();
        };
        bridge.event("c", &json!({"t":"hello","mod":15,"session":"one"}), &t).unwrap();
        bridge.event("c", &json!({"t":"rows","asked":400,"rows":[]}), &t).unwrap();
        deliver(&mut phone);
        let id = phone.sending(text, &[]).unwrap();
        phone.sent_as(Some(id.clone()));
        bridge.op(Op::Send { text: text.into(), attachments: vec![], client_id: Some(id.clone()), binding: None }).unwrap();
        deliver(&mut phone);
        let drop = json!({"t":"refused","message":"not sent","dropped":true,"itemId":bridge.waiting_words[0].id});
        bridge.event("c", &drop, &t).unwrap();
        deliver(&mut phone);
        assert_eq!(phone.resend(&id).unwrap().0, text);
    }

    #[test]
    fn what_claude_did_not_take_is_not_shown_as_waiting() {
        let t = target(1, None);
        let rows = json!({"t": "rows", "asked": 400, "rows": []});
        for (refused, left) in [
            (
                json!({"t": "refused", "message": "no", "dropped": true, "words": "two"}),
                ["here 1", "here 3"],
            ),
            // One that does not say which: they go in order.
            (
                json!({"t": "refused", "message": "no", "dropped": true}),
                ["here 2", "here 3"],
            ),
        ] {
            let (mut chat, buffer) = chat_that_said(json!([]), &["one", "two", "three"]);
            chat.event("c1", &refused, &t).unwrap();
            chat.event("c1", &rows, &t).unwrap();
            let ids: Vec<String> = told_said(&buffer).into_iter().map(|(id, _)| id).collect();
            assert_eq!(ids, left);
        }
        // Another phone's, or one that is no longer known: none here goes.
        let (mut chat, buffer) = chat_that_said(json!([]), &["one"]);
        chat.event(
            "c1",
            &json!({"t": "refused", "message": "no", "dropped": true, "words": "theirs"}),
            &t,
        )
        .unwrap();
        chat.event("c1", &rows, &t).unwrap();
        assert_eq!(told_said(&buffer), told(&[("here 1", "one")]));
    }

    #[test]
    fn a_post_with_half_a_character_in_it_is_heard() {
        let link = Link::default();
        let (tx, rx) = mpsc::channel();
        let request = |path: &str| Request {
            method: "POST".into(),
            path: path.into(),
            query: HashMap::from([("copy".to_string(), "c1".to_string())]),
            ..Default::default()
        };
        let body =
            br#"{"copy": "c1", "events": [{"t": "row", "content": "cut \ud83d"}, {"t": "step"}]}"#;
        assert_eq!(
            answer(&request("/ev"), Some(body.to_vec()), &link, &tx).0,
            200
        );
        match rx.try_recv() {
            Ok(Input::Agent(Piece::Events(copy, events))) => {
                assert_eq!((copy.as_str(), events.len()), ("c1", 2));
                assert_eq!(events[0]["content"], "cut \u{fffd}");
            }
            _ => panic!("it was not heard"),
        }
    }

    #[test]
    fn models_are_the_model_rows_choices() {
        assert_eq!(model_name("default", Some("claude-opus-5-5")), "Default (Opus 5.5)");
        assert_eq!(model_name("sonnet[1m]", None), "Sonnet (1M)");
        assert_eq!(model_name("opusplan", None), "Opus Plan");
        assert_eq!(pretty_model("claude-haiku-5-5-20261101"), "Haiku 5.5");
        let (mut chat, buffer, _) = chat();
        chat.event("c1", &json!({"t": "models", "options": ["default", "sonnet", "haiku"], "value": "Default (recommended)",
            "model": "claude-opus-5-5", "effort": "high"}), &target(1, None)).unwrap();
        let models = lines(&buffer).into_iter().find_map(|ev| match ev { Ev::Models { current, effort, models } => Some((current, effort, models)), _ => None }).unwrap();
        assert_eq!(models.0.as_deref(), Some("default"));
        assert_eq!(models.1.as_deref(), Some("high"));
        assert_eq!(models.2[0].name, "Default (Opus 5.5)");
        assert!(models.2[2].efforts.is_empty(), "haiku takes no effort");
    }

    #[test]
    fn commands_the_terminal_alone_shows_are_left_out() {
        let (mut chat, buffer, _) = chat();
        chat.event("c1", &json!({"t": "commands", "commands": [
            {"name": "compact", "description": "Free up context"}, {"name": "config", "description": "Open settings"},
            {"name": "__remote-workflow", "description": "x"}, {"name": "review", "description": "Review"}]}), &target(1, None)).unwrap();
        let names: Vec<String> = lines(&buffer).into_iter().find_map(|ev| match ev { Ev::Commands { commands } => Some(commands), _ => None })
            .unwrap().into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["/compact", "/review"]);
    }

    #[test]
    fn times_are_read_as_iso_8601_says() {
        assert_eq!(unix_of("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(unix_of("2000-03-01T00:00:00Z"), Some(951_868_800));
        assert_eq!(unix_of("2026-11-27T17:00:00Z"), Some(1_795_798_800));
        assert_eq!(unix_of("2026-11-27T17:00:00.750Z"), Some(1_795_798_800));
        assert_eq!(unix_of("2026-11-28T01:00:00+08:00"), Some(1_795_798_800));
        assert_eq!(unix_of("2026-11-27T12:00:00-0500"), Some(1_795_798_800));
        for bad in ["", "soon", "2026-11-27", "2026-13-01T00:00:00Z", "2026-11-27T25:00:00Z", "2026-11-27T17:00:00"] {
            assert_eq!(unix_of(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_context_is_broken_down_as_context_does_it() {
        let (mut chat, buffer, _) = chat();
        // As Claude Code 2.1.331 answers `usage({ breakdown: 'summary' })`,
        // its estimate 400 under what the model said.
        chat.event("c1", &json!({"t": "usage", "tokens": 16000, "window": 1000000, "percent": 2, "parts": [
            {"name": "System prompt", "tokens": 2424, "kind": "used"},
            {"name": "System tools", "tokens": 10109, "kind": "used"},
            {"name": "System tools (deferred)", "tokens": 12464, "kind": "deferred"},
            {"name": "Skills", "tokens": 2067, "kind": "used"},
            {"name": "Memory files", "tokens": 600, "kind": "used"},
            {"name": "Messages", "tokens": 400, "kind": "used"},
            {"name": "Something new", "tokens": 0, "kind": "used"},
            {"name": "Autocompact buffer", "tokens": 33000, "kind": "buffer"},
            {"name": "Free space", "tokens": 952000, "kind": "free"}],
            "compacts_at": 967000, "cost": 0.0494, "limits": [
                {"kind": "five_hour", "percent": 23.5, "resets": "2026-11-27T17:00:00Z"},
                {"kind": "seven_day", "percent": 140, "resets": "soon"},
                {"kind": "", "percent": 5}, {"kind": "spend_limit"}]}), &target(1, None)).unwrap();
        let context = lines(&buffer).into_iter().find_map(|ev| match ev { Ev::Context { context } => Some(context), _ => None }).unwrap();
        assert_eq!((context.used, context.window, context.compacts_at), (Some(16000), Some(1_000_000), Some(967_000)));
        let parts: Vec<(PartKind, u64)> = context.parts.iter().map(|p| (p.kind, p.tokens)).collect();
        assert_eq!(parts, [(PartKind::Tools, 12488), (PartKind::System, 2486), (PartKind::Instructions, 615), (PartKind::Messages, 410)]);
        assert_eq!(parts.iter().map(|p| p.1).sum::<u64>(), 16000 - 1, "rounded, it adds up to what the model took");
        assert_eq!(context.totals.cost, Some(0.0494));
        assert_eq!(context.totals.input, None, "no token totals: Claude keeps none for the session");
        let limits: Vec<_> = context.limits.iter().map(|l| (l.kind.as_str(), l.percent, l.resets_at)).collect();
        assert_eq!(limits, [("five_hour", 23.5, Some(1_795_798_800)), ("seven_day", 100.0, None)], "named, with a share, kept");

        // A mod from before the breakdown: the amount alone, as before.
        chat.event("c1", &json!({"t": "usage", "tokens": 3000, "window": 200000}), &target(1, None)).unwrap();
        let context = lines(&buffer).into_iter().rev().find_map(|ev| match ev { Ev::Context { context } => Some(context), _ => None }).unwrap();
        assert_eq!((context.used, context.window, context.parts.len(), context.compacts_at), (Some(3000), Some(200_000), 0, None));
        assert_eq!(context.totals.cost, None);
    }
}
