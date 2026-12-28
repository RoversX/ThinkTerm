//! `thinkterm run SCRIPT`: a Lua script that works with the panes. It runs in
//! a process of its own, over the connection `thinkterm cli` uses, so one
//! that hangs holds up nothing else.
//!
//! Its calls are named as in the configuration's `wezterm.mux`, which works
//! on the panes of its own process, and so is of no use in this one.

use crate::cli::wait::{exit_with, parse_timeout, Pacing, LATE_STATUS};
use crate::cli::{is_no_such_pane, no_such_pane, resolve_relative_cwd, UsageError};
use anyhow::{anyhow, ensure, Context};
use clap::{Parser, ValueHint};
use config::keyassignment::SpawnTabDomain;
use config::lua::mlua::{
    self, ChunkMode, Function, Lua, LuaSerdeExt, MetaMethod, Table, UserData, UserDataMethods,
    Value, Variadic,
};
use mux::command_spec::{CommandSpec, CommandSpecExt};
use mux::domain::RequiredCwdUnavailable;
use mux::pane::PaneId;
use mux::renderable::RenderableDimensions;
use mux::tab::{SplitDirection, SplitRequest, SplitSize, TabId};
use mux::window::WindowId;
use portable_pty::cmdbuilder::CommandBuilder;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use std::collections::HashMap;
use std::convert::TryFrom;
use std::future::Future;
use std::io::{ErrorKind, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use termwiz::input::{KeyCode, KeyEvent, Modifiers};
use thinkterm_proto::{PaneExit, PaneRunState, ProgramState, ShellCommands};
use wezterm_client::client::Client;
use wezterm_term::{Line, SemanticType, StableRowIndex, TerminalSize};

/// How long a shell that has just started may take to its first prompt.
const FIRST_PROMPT: Duration = Duration::from_secs(15);

/// How long a shell sits at its prompt before what was typed there is taken
/// to have started no command: longer than most take to show the prompt.
const QUIET: Duration = Duration::from_secs(3);

/// How long a shell sits at its prompt after a key that stops a program: it
/// may have come just as that ended by itself, and be the prompt's then.
const SETTLED: Duration = Duration::from_millis(250);

/// How many of a pane's last rows are searched for the command entered last.
const ROWS_SEARCHED: StableRowIndex = 5_000;

#[derive(Debug, Parser, Clone)]
pub struct ScriptCommand {
    /// The script, a file of Lua 5.4, and what to give it: all that follows
    /// its name is the script's, which has it in `arg` and `...`
    #[arg(
        required = true,
        trailing_var_arg = true,
        value_names = ["SCRIPT", "ARGS"],
        value_hint = ValueHint::FilePath
    )]
    script: Vec<String>,
}

impl ScriptCommand {
    pub async fn run(self, client: Client) -> anyhow::Result<()> {
        let (name, args) = self.script.split_first().context("no script")?;
        let source = std::fs::read(name).map_err(|err| UsageError(format!("{name}: {err}")))?;
        // A window can stay open through an update. Ask the running process.
        let can_relay = matches!(
            client
                .send_pdu(codec::Pdu::CheckScriptRelay(codec::CheckScriptRelay {}))
                .await?,
            codec::Pdu::UnitResponse(_)
        );
        let session = Session {
            client,
            can_relay,
            due: Mutex::default(),
        };
        let lua = context(name, args, Arc::new(session))?;
        let ran = lua
            .load(script_text(&source))
            .set_name(format!("@{name}"))
            // Lua's compiled form is run unchecked, and can crash it.
            .set_mode(ChunkMode::Text)
            .call_async::<_, ()>(args.iter().cloned().collect::<Variadic<_>>())
            .await;
        // Windows would lose what `io.write` still holds.
        if let Err(err) = ran.and(flush(&lua)) {
            eprintln!("{}", err.to_string().trim_end());
            exit_with(1);
        }
        Ok(())
    }
}

/// The part of the file that is Lua: not a byte order mark, nor a first line
/// that is for the shell (`#!`). Its line break stays, so that errors give
/// the lines the file has.
fn script_text(source: &[u8]) -> &[u8] {
    let source = source.strip_prefix(b"\xef\xbb\xbf").unwrap_or(source);
    if source.first() != Some(&b'#') {
        return source;
    }
    let end = source.iter().position(|byte| *byte == b'\n');
    &source[end.unwrap_or(source.len())..]
}

/// Lua's `print`, which the configuration's puts in the log. It goes out the
/// way the other commands' words do: Lua's own way, a Windows console shows
/// anything past ASCII as something else.
fn print(lua: &Lua, words: Variadic<Value>) -> mlua::Result<()> {
    let tostring: Function = lua.globals().get("tostring")?;
    let mut line = Vec::new();
    for word in words {
        let word: mlua::String = tostring.call(word)?;
        line.extend_from_slice(word.as_bytes());
        line.push(b'\t');
    }
    line.pop();
    line.push(b'\n');
    // `io.write` has a buffer of its own, and what is in it comes first.
    flush(lua)?;
    write_line(std::io::stdout().lock(), &line)
}

fn write_line(mut out: impl Write, line: &[u8]) -> mlua::Result<()> {
    match out.write_all(line).and_then(|()| out.flush()) {
        // Nobody is reading any more, as after `| head`.
        Err(err) if err.kind() == ErrorKind::BrokenPipe => exit_with(0),
        result => result.map_err(mlua::Error::external),
    }
}

/// Where nobody reads any more, `io.write` ends the script as `print` does:
/// one that writes on for ever would never know. The values are looked at
/// here, for an error to name the script's line and not one of these.
const WRITE: &str = r#"
    local stdout, exit, file = io.stdout, os.exit, getmetatable(io.stdout).__index
    local to_file, to_output = file.write, io.write
    local function check(...)
        local given = table.pack(...)
        for i = 1, given.n do
            local kind = type(given[i])
            if kind ~= 'string' and kind ~= 'number' then
                error(("bad argument #%d to 'write' (string expected, got %s)"):format(i, kind), 3)
            end
        end
    end
    local function done(to, ok, ...)
        if not ok and to == stdout then
            if select(2, ...) == 32 then exit(0) end
            error((...), 3)
        end
        return ok, ...
    end
    function file.write(to, ...)
        check(...)
        return done(to, to_file(to, ...))
    end
    function io.write(...)
        check(...)
        return done(io.output(), to_output(...))
    end
"#;

fn flush(lua: &Lua) -> mlua::Result<()> {
    lua.load(r#"
        local ok, why, code = io.stdout:flush()
        if not ok and code == 32 then os.exit(0) end
        assert(ok, why)
    "#).exec()
}

/// What the script finds: Lua, the `wezterm` module the configuration has
/// too, with a `mux` that reaches the panes, and its arguments.
fn context(name: &str, args: &[String], session: Arc<Session>) -> anyhow::Result<Lua> {
    let lua = config::lua::make_lua_context(&config::CONFIG_DIRS[0].join("thinkterm.lua"))?;
    {
        lua.globals().set("print", lua.create_function(print)?)?;
        lua.load(WRITE).exec()?;

        // What it requires is looked for beside it first.
        let folder = match Path::new(name).parent() {
            Some(folder) if folder != Path::new("") => folder.display().to_string(),
            _ => ".".to_string(),
        };
        let package: Table = lua.globals().get("package")?;
        let elsewhere: String = package.get("path")?;
        let path = format!("{folder}/?.lua;{folder}/?/init.lua;{elsewhere}");
        package.set("path", path)?;

        let arg = lua.create_sequence_from(args.iter().map(String::as_str))?;
        arg.set(0, name)?;
        lua.globals().set("arg", arg)?;

        let mux = lua.create_table()?;
        let here = session.clone();
        let current = lua.create_function(move |_, ()| finish(here.pane(None)))?;
        mux.set("current_pane", current)?;
        let get = lua.create_function(move |_, id: PaneId| finish(session.pane(Some(id))))?;
        mux.set("get_pane", get)?;
        config::lua::get_or_create_module(&lua, "wezterm")?.set("mux", mux)?;
    }
    Ok(lua)
}

/// Runs one of the script's calls to its end. The script is all this process
/// does, so nothing waits meanwhile, and a call made in a coroutine or from
/// within `table.sort` is like any other.
fn finish<T>(call: impl Future<Output = anyhow::Result<T>>) -> mlua::Result<T> {
    smol::block_on(call).map_err(|err| mlua::Error::external(format!("{err:#}")))
}

/// The table of options a call was given, if any. One it does not know is an
/// error, rather than a misspelled option that does nothing.
fn options<T: DeserializeOwned + Default>(lua: &Lua, table: Option<Table>) -> mlua::Result<T> {
    let Some(table) = table else {
        return Ok(T::default());
    };
    lua.from_value(Value::Table(table)).map_err(|err| {
        mlua::Error::external(err.to_string().replacen("deserialize error: ", "", 1))
    })
}

/// What the script's calls share.
struct Session {
    client: Client,
    can_relay: bool,
    /// How many commands each pane's shell will have finished once it has
    /// taken what the script typed there, and how long it is to sit at its
    /// prompt then.
    due: Mutex<HashMap<PaneId, (u64, Duration)>>,
}

impl Session {
    async fn pane(self: &Arc<Self>, id: Option<PaneId>) -> anyhow::Result<Pane> {
        let id = self.client.resolve_pane_id(id).await.map_err(|_| {
            anyhow!(
                "there is no current pane: the script was started in none, and none has the focus"
            )
        })?;
        let session = self.clone();
        let pane = Pane { session, id };
        // Asked only so that a pane that is not there is said here.
        pane.dimensions().await?;
        Ok(pane)
    }
}

/// How something the script waited for ended: its status, or none and why.
type Ended = (Option<i64>, Option<String>);

fn ended(exit: PaneExit) -> Ended {
    let why = match (exit.signal, exit.code) {
        (Some(signal), _) => Some(format!("ended by {signal}")),
        (None, None) => Some("ended without a known status".to_string()),
        (None, Some(_)) => None,
    };
    (exit.code.map(i64::from), why)
}

#[derive(Clone)]
struct Pane {
    session: Arc<Session>,
    id: PaneId,
}

impl UserData for Pane {
    fn add_methods<'lua, M: UserDataMethods<'lua, Self>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(format!("Pane({})", this.id))
        });
        methods.add_method("pane_id", |_, this, ()| Ok(this.id));
        methods.add_method("window", |_, this, ()| finish(this.window()));
        methods.add_method("split", |lua, this, table: Option<Table>| {
            finish(this.split(options(lua, table)?))
        });
        methods.add_method("send_text", |_, this, text: mlua::String| {
            finish(this.send_text(text.as_bytes().to_vec()))
        });
        methods.add_method("send_paste", |_, this, text: String| {
            finish(this.send_paste(text))
        });
        methods.add_method("get_lines_as_text", |_, this, rows: Option<usize>| {
            finish(this.text(rows))
        });
        type Command<'lua> = (String, Option<Table<'lua>>);
        methods.add_method("run", |lua, this, (command, table): Command| {
            finish(within(options(lua, table)?, this.run(&command)))
        });
        methods.add_method("wait", |lua, this, table: Option<Table>| {
            finish(within(options(lua, table)?, this.wait()))
        });
        methods.add_method("close", |_, this, ()| finish(this.close()));
    }
}

impl Pane {
    fn client(&self) -> &Client {
        &self.session.client
    }

    /// `err`, plainly when it is that the pane is not there.
    fn about(&self, err: anyhow::Error) -> anyhow::Error {
        if is_no_such_pane(&err) {
            no_such_pane(self.id)
        } else {
            err
        }
    }

    async fn dimensions(&self) -> anyhow::Result<RenderableDimensions> {
        let pane_id = self.id;
        let asked = self
            .client()
            .get_dimensions(codec::GetPaneRenderableDimensions { pane_id })
            .await;
        Ok(asked.map_err(|err| self.about(err))?.dimensions)
    }

    async fn window(&self) -> anyhow::Result<Window> {
        let panes = self.client().list_panes().await?;
        let mut entries = panes.tabs.iter().flat_map(|tab| tab.entries());
        let entry = entries
            .find(|entry| entry.pane_id == self.id)
            .ok_or_else(|| no_such_pane(self.id))?;
        let remote = panes.pane_machines.contains_key(&self.id);
        Ok(Window {
            session: self.session.clone(),
            id: entry.window_id,
            workspace: entry.workspace.clone(),
            remote,
            // A standalone mux can mirror a pane without naming its machine.
            // A mirror never reports a tty of its own.
            direct: !remote && entry.tty_name.is_some(),
        })
    }

    async fn split(&self, options: SplitOptions) -> anyhow::Result<Pane> {
        let side = options.direction;
        let split_request = SplitRequest {
            direction: match side {
                Direction::Left | Direction::Right => SplitDirection::Horizontal,
                Direction::Top | Direction::Bottom => SplitDirection::Vertical,
            },
            target_is_second: matches!(side, Direction::Right | Direction::Bottom),
            size: split_size(options.size)?,
            top_level: options.top_level,
        };
        let program = Program {
            args: options.args,
            cwd: options.cwd,
            set_environment_variables: options.set_environment_variables,
        };
        let env = if program.is_default() {
            Environment::Host
        } else {
            self.window().await?.environment(false)
        };
        let (command, command_dir) = program.spec(env)?;
        let split = codec::SplitPane {
            pane_id: self.id,
            split_request,
            command,
            command_dir,
            domain: SpawnTabDomain::CurrentPaneDomain,
            move_pane_id: None,
        };
        let spawned = self.client().split_pane(split).await;
        let id = spawned.map_err(|err| self.about(not_started(err)))?.pane_id;
        let session = self.session.clone();
        Ok(Pane { session, id })
    }

    async fn send_text(&self, data: Vec<u8>) -> anyhow::Result<()> {
        self.expect(&data).await?;
        let pane_id = self.id;
        let sent = self
            .client()
            .write_to_pane(codec::WriteToPane { pane_id, data })
            .await;
        sent.map(drop).map_err(|err| self.about(err))
    }

    async fn send_paste(&self, data: String) -> anyhow::Result<()> {
        self.expect(data.as_bytes()).await?;
        let pane_id = self.id;
        let sent = self
            .client()
            .send_paste(codec::SendPaste { pane_id, data })
            .await;
        sent.map(drop).map_err(|err| self.about(err))
    }

    /// Notes the commands `text` is about to start or end in the shell, for
    /// `run` to wait until they have finished: it would take the status of
    /// one of these for that of its own.
    async fn expect(&self, text: &[u8]) -> anyhow::Result<()> {
        let (lines, stops) = keys_in(text);
        if lines + stops > 0 {
            if let Some(PaneRunState { shell, .. }) = self.state().await? {
                let mut due = self.session.due.lock().unwrap();
                let (due, sits) = due.entry(self.id).or_default();
                // One that runs counts too, whoever started it, and it is
                // that one the first key to stop a program is for.
                *due = (*due).max(shell.finished + u64::from(shell.running));
                let stopped = stops > 0 && *due > shell.finished;
                *due += lines + stops - u64::from(stopped);
                if stopped {
                    *sits = SETTLED;
                }
            }
        }
        Ok(())
    }

    /// The last `rows` rows of the pane, or those on its screen, without the
    /// blanks that end them.
    async fn text(&self, rows: Option<usize>) -> anyhow::Result<String> {
        let shown = self.dimensions().await?;
        let end = shown.physical_top + shown.viewport_rows as StableRowIndex;
        let start = match rows.map(StableRowIndex::try_from) {
            Some(Ok(rows)) => end.saturating_sub(rows).max(shown.scrollback_top),
            Some(Err(_)) => shown.scrollback_top,
            None => shown.physical_top,
        };
        let (pane_id, lines) = (self.id, vec![start..end]);
        let read = self
            .client()
            .get_lines(codec::GetLines { pane_id, lines })
            .await?;
        let mut text = String::new();
        for (_, line) in read.lines.extract_data().0 {
            text.push_str(line.as_str().trim_end());
            text.push('\n');
        }
        text.truncate(text.trim_end().len());
        Ok(text)
    }

    /// What the pane's program and its shell are doing, or none once the pane
    /// has closed with nothing known of how its program ended.
    async fn state(&self) -> anyhow::Result<Option<PaneRunState>> {
        let pane_id = self.id;
        let mut closed = None;
        loop {
            let ask = codec::GetPaneRunState { pane_id };
            match self.client().get_pane_run_state(ask).await {
                Ok(answer) => return Ok(Some(answer.state)),
                Err(err) if !is_no_such_pane(&err) => return Err(err),
                // A pane can close before its program's status is known.
                Err(_) if closed.get_or_insert_with(Instant::now).elapsed() < LATE_STATUS => {
                    smol::Timer::after(Duration::from_millis(50)).await;
                }
                Err(_) => return Ok(None),
            }
        }
    }

    /// Types `command` at the prompt of the pane's shell, and waits for it
    /// to end.
    async fn run(&self, command: &str) -> anyhow::Result<Ended> {
        let command = one_line(command)?;
        if !self.session.can_relay && !self.window().await?.direct {
            anyhow::bail!(UPDATE_RELAY);
        }
        let data = command.to_string();
        let Some(before) = self.prompt().await? else {
            return Ok(self.closed());
        };
        let pane_id = self.id;
        let paste = self.client().send_paste(codec::SendPaste { pane_id, data });
        paste_then_enter(paste, async {
            self.session.due.lock().unwrap().insert(pane_id, (before + 1, Duration::ZERO));
            self.client().key_down(codec::SendKeyDown {
                pane_id,
                event: KeyEvent {
                    key: KeyCode::Enter,
                    modifiers: Modifiers::NONE,
                },
                input_serial: codec::InputSerial::now(),
            }).await
        }).await?;
        let mut pacing = Pacing::new();
        while let Some(state) = self.state().await? {
            if state.shell.finished > before {
                let why = match state.shell.last_exit {
                    // Twice, since it was last asked: a second command, or a
                    // shell that loads the integration twice.
                    _ if state.shell.finished > before + 1 && !self.ran_last(command).await? => {
                        "another command ran in the pane too, so its status is not known"
                    }
                    Some(status) => return Ok((Some(status.into()), None)),
                    None => "the shell gave no status",
                };
                return Ok((None, Some(why.to_string())));
            }
            if let ProgramState::Exited(exit) = state.program {
                return Ok(ended(exit));
            }
            pacing.pause().await;
        }
        Ok(self.closed())
    }

    /// Whether `command` is the last one entered in the pane, by what that
    /// shows.
    async fn ran_last(&self, command: &str) -> anyhow::Result<bool> {
        let shown = self.dimensions().await?;
        let end = shown.physical_top + shown.viewport_rows as StableRowIndex;
        let start = (end - ROWS_SEARCHED).max(shown.scrollback_top);
        let (pane_id, lines) = (self.id, vec![start..end]);
        let read = self
            .client()
            .get_lines(codec::GetLines { pane_id, lines })
            .await?;
        let rows = read.lines.extract_data().0;
        Ok(entered_last(rows.iter().map(|(_, row)| row)).as_deref() == Some(command.trim_end_matches(' ')))
    }

    /// Waits until the pane's shell is at its prompt and has taken what the
    /// script typed there. Gives how many commands it has finished, or none
    /// once it has ended.
    async fn prompt(&self) -> anyhow::Result<Option<u64>> {
        let due = self.session.due.lock().unwrap().get(&self.id).copied();
        let (due, sits) = due.unwrap_or_default();
        let mut shell = ShellCommands::default();
        let mut since = Instant::now();
        let mut pacing = Pacing::new();
        while let Some(state) = self.state().await? {
            if let ProgramState::Exited(_) = state.program {
                break;
            }
            if shell != state.shell {
                shell = state.shell;
                since = Instant::now();
            }
            if !shell.reported {
                ensure!(
                    since.elapsed() < FIRST_PROMPT,
                    "pane {}'s shell does not say when its commands finish: load ThinkTerm's \
                     shell integration in it, or start the program with `args` and use `wait`",
                    self.id
                );
            } else if shell.running {
                self.ensure_not_own()?;
            } else if since.elapsed() >= if shell.finished < due { QUIET } else { sits } {
                return Ok(Some(shell.finished));
            }
            pacing.pause().await;
        }
        Ok(None)
    }

    /// Waits for the program the pane was opened with to end.
    async fn wait(&self) -> anyhow::Result<Ended> {
        self.ensure_not_own()?;
        let mut pacing = Pacing::new();
        while let Some(state) = self.state().await? {
            if let ProgramState::Exited(exit) = state.program {
                return Ok(ended(exit));
            }
            pacing.pause().await;
        }
        Ok(self.closed())
    }

    fn closed(&self) -> Ended {
        (None, Some(format!("pane {} has closed", self.id)))
    }

    /// The shell of the pane the script runs in is busy with the script.
    fn ensure_not_own(&self) -> anyhow::Result<()> {
        ensure!(
            std::env::var("WEZTERM_PANE").ok() != Some(self.id.to_string()),
            "pane {} is the one this script runs in, so waiting for it would never end: \
             split it, or open a tab",
            self.id
        );
        Ok(())
    }

    /// Closes the pane. One that has closed already is as it should be.
    async fn close(&self) -> anyhow::Result<()> {
        let pane_id = self.id;
        match self.client().kill_pane(codec::KillPane { pane_id }).await {
            Err(err) if !is_no_such_pane(&err) => Err(err),
            _ => Ok(()),
        }
    }
}

struct Tab(TabId);

impl UserData for Tab {
    fn add_methods<'lua, M: UserDataMethods<'lua, Self>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(format!("Tab({})", this.0))
        });
        methods.add_method("tab_id", |_, this, ()| Ok(this.0));
    }
}

#[derive(Clone)]
struct Window {
    session: Arc<Session>,
    id: WindowId,
    workspace: String,
    // What the server reported about the pane this window came from.
    remote: bool,
    direct: bool,
}

const UPDATE_RELAY: &str =
    "update and restart the ThinkTerm window or session server before running commands through it";

impl UserData for Window {
    fn add_methods<'lua, M: UserDataMethods<'lua, Self>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(format!("Window({})", this.id))
        });
        methods.add_method("window_id", |_, this, ()| Ok(this.id));
        methods.add_method("spawn_tab", |lua, this, table: Option<Table>| {
            finish(this.spawn_tab(options(lua, table)?))
        });
    }
}

impl Window {
    fn environment(&self, new_tab: bool) -> Environment {
        let client = &self.session.client;
        // A window's default domain can be remote even for a local pane.
        if !self.session.can_relay
            && (!self.direct || (new_tab && crate::cli::thread::reached_window(client).is_some()))
        {
            Environment::Unverified
        } else if new_tab || self.remote || !crate::cli::thread::on_this_machine(client) {
            Environment::Host
        } else {
            Environment::Script
        }
    }

    async fn spawn_tab(&self, program: Program) -> anyhow::Result<(Tab, Pane, Window)> {
        let (command, command_dir) = program.spec(self.environment(true))?;
        let spawn = codec::SpawnV2 {
            domain: SpawnTabDomain::DefaultDomain,
            window_id: Some(self.id),
            command,
            command_dir,
            // The tab gets the size of the window's others.
            size: TerminalSize::default(),
            workspace: self.workspace.clone(),
        };
        let spawned = self.session.client.spawn_v2(spawn).await;
        let spawned = spawned.map_err(not_started)?;
        let (session, id) = (self.session.clone(), spawned.pane_id);
        Ok((Tab(spawned.tab_id), Pane { session, id }, self.clone()))
    }
}

#[derive(Deserialize, Default, Clone, Copy)]
enum Direction {
    Left,
    #[default]
    Right,
    Top,
    Bottom,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct SplitOptions {
    direction: Direction,
    size: Option<f64>,
    top_level: bool,
    args: Vec<String>,
    cwd: Option<String>,
    set_environment_variables: HashMap<String, String>,
}

/// What to start in a new pane: the user's shell unless `args` says else.
#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Program {
    args: Vec<String>,
    cwd: Option<String>,
    set_environment_variables: HashMap<String, String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Environment {
    Script,
    Host,
    Unverified,
}

impl Program {
    fn is_default(&self) -> bool {
        self.args.is_empty() && self.cwd.is_none() && self.set_environment_variables.is_empty()
    }

    /// The program and its folder, as the server is asked for them.
    fn spec(self, env: Environment) -> anyhow::Result<(Option<CommandSpec>, Option<String>)> {
        if self.is_default() {
            return Ok((None, None));
        }
        // An old relay would forward its own OS's fallback PATH. Only a
        // PATH supplied by the script is unambiguous across that hop.
        if env == Environment::Unverified {
            ensure!(
                self.set_environment_variables.contains_key("PATH"),
                "{UPDATE_RELAY}, or specify PATH in set_environment_variables"
            );
        }
        let folder = match self.cwd {
            // The server knows the home folder by this.
            Some(folder) if folder == "~" || folder.starts_with("~/") => Some(folder),
            folder => resolve_relative_cwd(folder.map(Into::into))?,
        };
        let mut command = if self.args.is_empty() {
            CommandBuilder::new_default_prog()
        } else {
            CommandBuilder::from_argv(self.args.into_iter().map(Into::into).collect())
        };
        for (name, value) in self.set_environment_variables {
            command.env(name, value);
        }
        // A folder that is not there is an error: the script's commands
        // would be run in the home folder instead.
        command.set_require_cwd(folder.is_some());
        let spec = match env {
            Environment::Host | Environment::Unverified => CommandSpec::with_host_env(&command),
            Environment::Script => CommandSpec::from_command_builder(&command),
        };
        Ok((Some(spec), folder))
    }
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct WaitOptions {
    timeout: Option<Limit>,
}

/// Seconds, or what `--timeout` takes, such as "10m".
#[derive(Deserialize)]
#[serde(
    untagged,
    expecting = "timeout is a number of seconds, or text such as \"10m\""
)]
enum Limit {
    Seconds(f64),
    Written(String),
}

/// Dropping the wait while the paste is unconfirmed must also drop the
/// unpolled Enter. Sending it could execute unrelated text at the prompt.
async fn paste_then_enter<T>(
    paste: impl Future<Output = anyhow::Result<T>>,
    enter: impl Future<Output = anyhow::Result<T>>,
) -> anyhow::Result<()> {
    paste.await?;
    enter.await?;
    Ok(())
}

/// `work`, unless its time is up first.
async fn within(
    options: WaitOptions,
    work: impl Future<Output = anyhow::Result<Ended>>,
) -> anyhow::Result<Ended> {
    let limit = match options.timeout {
        None => return work.await,
        Some(Limit::Written(text)) => parse_timeout(&text)?,
        Some(Limit::Seconds(seconds)) => Duration::try_from_secs_f64(seconds)
            .map_err(|err| anyhow!("timeout = {seconds}: {err}"))?,
    };
    let time_up = async {
        smol::Timer::after(limit).await;
        Ok((None, Some("timed out".to_string())))
    };
    smol::future::or(time_up, work).await
}

/// A share of the pane below 1, or a number of cells; half without one.
fn split_size(size: Option<f64>) -> anyhow::Result<SplitSize> {
    let size = size.unwrap_or(0.5);
    ensure!(
        size > 0.0 && size <= f64::from(u16::MAX),
        "size = {size}: it is a share below 1, such as 0.3, or a number of cells"
    );
    Ok(if size < 1.0 {
        SplitSize::Percent((size * 100.0).round().clamp(1.0, 99.0) as u8)
    } else {
        SplitSize::Cells(size as usize)
    })
}

/// `command` as it is typed at a prompt: on one line, which Enter ends.
fn one_line(command: &str) -> anyhow::Result<&str> {
    let command = command.trim_end_matches(|c| c == '\r' || c == '\n');
    ensure!(!command.trim().is_empty(), "there is no command to run");
    ensure!(
        !command.contains(char::is_control),
        "a command to run is one line, with no line breaks or other control characters in it"
    );
    Ok(command)
}

/// The last command entered at a prompt. Only the final row can have
/// trailing padding. Spaces at a wrap can be part of a quoted argument.
fn entered_last<'a>(rows: impl DoubleEndedIterator<Item = &'a Line>) -> Option<String> {
    let mut below = String::new();
    for row in rows.rev() {
        let mut typed = String::new();
        for cell in row.visible_cells() {
            if cell.attrs().semantic_type() == SemanticType::Input {
                typed.push_str(cell.str());
            }
        }
        typed.push_str(&below);
        let first = row.visible_cells().next();
        match first.map(|cell| cell.attrs().semantic_type()) {
            Some(SemanticType::Prompt) if !typed.trim().is_empty() => {
                typed.truncate(typed.trim_end_matches(' ').len());
                return Some(typed);
            }
            // The rest of one that takes more than a row.
            Some(SemanticType::Input) => below = typed,
            _ => below.clear(),
        }
    }
    None
}

/// The keys in `text` after which a shell may say that a command finished:
/// how many line breaks, each of which is Enter, and how many that stop a
/// program, which are Ctrl+C, Ctrl+D, Ctrl+Z and Ctrl+\.
fn keys_in(text: &[u8]) -> (u64, u64) {
    let count = |keys: &[u8]| text.iter().filter(|key| keys.contains(key)).count() as u64;
    (count(b"\r\n"), count(b"\x03\x04\x1a\x1c"))
}

/// Why a program was not started. The server's own words can repeat all it
/// was asked for, the environment with its secrets included.
fn not_started(err: anyhow::Error) -> anyhow::Error {
    let words = format!("{err:#}");
    match RequiredCwdUnavailable::from_message(&words) {
        Some(missing) => anyhow!("{}: {}", missing.dir.display(), missing.detail),
        None if words.contains(" command=") => {
            anyhow!("not started: {}", words.rsplit(": ").next().unwrap_or(""))
        }
        None => err,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use termwiz::cell::{Cell, CellAttributes};

    /// The options `text`, a Lua table, stands for, or what is wrong with it.
    fn read<T: DeserializeOwned + Default>(text: &str) -> Result<T, String> {
        let lua = Lua::new();
        let table = lua.load(text).eval().unwrap();
        options(&lua, table).map_err(|err| err.to_string())
    }

    fn spec(text: &str) -> (Option<CommandBuilder>, Option<String>) {
        let (command, folder) = read::<Program>(text).unwrap().spec(Environment::Script).unwrap();
        (command.map(CommandSpec::into_command_builder), folder)
    }

    #[test]
    fn a_failed_stdout_write_or_flush_is_a_script_error() {
        struct Full(bool);
        impl Write for Full {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                if self.0 { Err(ErrorKind::StorageFull.into()) } else { Ok(data.len()) }
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Err(ErrorKind::StorageFull.into())
            }
        }
        assert!(write_line(Full(true), b"result").is_err());
        assert!(write_line(Full(false), b"result").is_err());
        let lua = Lua::new();
        lua.load("io.write = function() return nil, 'disk full', 28 end").exec().unwrap();
        lua.load(WRITE).exec().unwrap();
        assert!(lua.load("io.write('result')").exec().unwrap_err().to_string().contains("disk full"));
        lua.load("io.stdout = {flush = function() return nil, 'disk full', 28 end}").exec().unwrap();
        assert!(flush(&lua).unwrap_err().to_string().contains("disk full"));
    }

    #[test]
    fn everything_after_the_script_is_for_the_script() {
        let line = ["run", "a.lua", "--help", "-V", "--", "-x", "b"];
        let parsed = ScriptCommand::try_parse_from(line).unwrap();
        assert_eq!(parsed.script, &line[1..]);
        assert!(ScriptCommand::try_parse_from(["run"]).is_err());
        assert!(ScriptCommand::try_parse_from(["run", "--nosuch", "a.lua"]).is_err());
    }

    #[test]
    fn a_first_line_for_the_shell_is_skipped_and_still_counted() {
        for (file, lua) in [
            ("x = 1", "x = 1"),
            ("#!/usr/bin/env -S thinkterm run\nx = 1", "\nx = 1"),
            ("\u{feff}x = 1", "x = 1"),
            ("\u{feff}#!x\r\nx = 1", "\nx = 1"),
            ("#!x", ""),
            ("", ""),
        ] {
            assert_eq!(script_text(file.as_bytes()), lua.as_bytes(), "{file:?}");
        }
    }

    #[test]
    fn a_split_is_right_and_half_unless_told() {
        let options: SplitOptions = read("nil").unwrap();
        assert!(matches!(options.direction, Direction::Right));
        assert_eq!(split_size(options.size).unwrap(), SplitSize::Percent(50));
        let options: SplitOptions = read("{ direction = 'Top', size = 12 }").unwrap();
        assert!(matches!(options.direction, Direction::Top));
        assert_eq!(split_size(options.size).unwrap(), SplitSize::Cells(12));

        for (share, percent) in [(0.29, 29), (0.001, 1), (0.999, 99)] {
            let size = split_size(Some(share)).unwrap();
            assert_eq!(size, SplitSize::Percent(percent), "{share}");
        }
        for wrong in [0.0, -1.0, f64::NAN, 65_536.0] {
            assert!(split_size(Some(wrong)).is_err(), "{}", wrong);
        }
    }

    #[test]
    fn the_last_command_entered_is_the_one_at_the_last_prompt_with_any() {
        let rows = |rows: &[&[(SemanticType, &str)]]| -> Option<String> {
            let row = |pieces: &&[(SemanticType, &str)]| {
                let cells = pieces.iter().flat_map(|(kind, text)| {
                    let mut attrs = CellAttributes::blank();
                    attrs.set_semantic_type(*kind);
                    text.chars().map(move |c| Cell::new(c, attrs.clone()))
                });
                Line::from_cells(cells.collect(), 0)
            };
            entered_last(rows.iter().map(row).collect::<Vec<_>>().iter())
        };
        use SemanticType::{Input, Output, Prompt};
        let first: &[_] = &[(Prompt, "$ "), (Input, "sleep 9;  ls")];
        let next: &[_] = &[(Prompt, "$ "), (Input, " ")];
        assert_eq!(rows(&[first, &[(Output, "a $ b")], next]).as_deref(), Some("sleep 9;  ls"));
        // One that takes more than a row, and one after it.
        assert_eq!(rows(&[first, &[(Input, "-la")], next]).as_deref(), Some("sleep 9;  ls-la"));
        let wrapped = rows(&[&[(Prompt, "$ "), (Input, "test 'a ")], &[(Input, "b' = ab   ")], next]);
        assert_eq!(wrapped.as_deref(), Some("test 'a b' = ab"));
        assert_ne!(wrapped.as_deref(), Some("test 'ab' = ab"));
        assert_eq!(rows(&[first, &[(Prompt, "$ "), (Input, "false")], next]).as_deref(), Some("false"));
        assert_eq!(rows(&[&[(Input, "ls")], &[(Output, "a")], next]), None);
    }

    #[test]
    fn a_misspelled_option_is_an_error_that_names_it() {
        for (wrong, name) in [
            (read::<SplitOptions>("{ dir = 'Left' }").err(), "`dir`"),
            (read::<SplitOptions>("{ direction = 'Up' }").err(), "`Up`"),
            (read::<Program>("{ size = 3 }").err(), "`size`"),
            (read::<WaitOptions>("{ timeouts = 3 }").err(), "`timeouts`"),
            (read::<WaitOptions>("{ timeout = {} }").err(), "\"10m\""),
        ] {
            assert!(wrong.as_ref().unwrap().contains(name), "{:?}", wrong);
        }
    }

    #[test]
    fn a_pane_starts_what_the_script_says_where_it_says() {
        // With nothing said the server is asked for no program, and opens
        // what it opens by hand: none of the script's environment goes along.
        assert_eq!(spec("nil"), (None, None));
        assert_eq!(spec("{}"), (None, None));

        let (command, folder) = spec("{ args = { 'ls', '-l' } }");
        let command = command.unwrap();
        assert_eq!(command.get_argv(), &["ls", "-l"]);
        assert_eq!((folder, command.get_require_cwd()), (None, false));

        let here = std::env::current_dir().unwrap();
        let (command, folder) = spec("{ cwd = 'sub' }");
        let command = command.unwrap();
        assert!(command.is_default_prog() && command.get_require_cwd());
        assert_eq!(folder.unwrap(), here.join("sub").to_str().unwrap());
        assert_eq!(spec("{ cwd = '~/x' }").1.unwrap(), "~/x");

        let (command, _) = spec("{ set_environment_variables = { A = 'b c' } }");
        let command = command.unwrap();
        assert!(command.is_default_prog() && !command.get_require_cwd());
        assert_eq!(command.get_env("A").unwrap(), "b c");
    }

    #[test]
    fn remote_script_commands_send_only_the_settings_named_in_lua() {
        use thinkterm_proto::EnvVar;
        let remote = |text: &str| {
            read::<Program>(text).unwrap().spec(Environment::Host).unwrap().0.unwrap()
        };
        assert!(remote("{ args = { 'ls' } }").env == [EnvVar::HOST_BASE]);
        let folder = remote("{ cwd = '~/project' }");
        assert!(folder.require_cwd);
        assert!(folder.env == [EnvVar::HOST_BASE]);
        let sent = remote("{ set_environment_variables = { PORT = '3000' } }");
        assert_eq!(sent.env.len(), 2);
        assert_eq!(sent.env[0], EnvVar::HOST_BASE);
        assert_eq!(sent.env[1].key, b"PORT");
        assert_eq!(sent.env[1].value, b"3000");
        assert!(!sent.env[1].is_from_base_env);
    }

    #[test]
    fn a_command_is_one_line() {
        assert_eq!(one_line("make -j 8\r\n").unwrap(), "make -j 8");
        for wrong in ["", " \n", "a\nb", "a\tb", "a\x03", "a\x1b[201~b"] {
            assert!(one_line(wrong).is_err(), "{:?}", wrong);
        }
    }

    #[test]
    fn typed_text_is_known_by_the_keys_that_start_and_stop_commands() {
        for (text, keys) in [
            ("ls", (0, 0)),
            ("ls\r", (1, 0)),
            ("ls\r\n", (2, 0)),
            ("a\nb\n", (2, 0)),
            ("\x03ls\r", (1, 1)),
            ("\x1b[A", (0, 0)),
        ] {
            assert_eq!(keys_in(text.as_bytes()), keys, "{text:?}");
        }
    }

    #[test]
    fn an_unverified_relay_never_guesses_the_hosts_path() {
        let prepare = |text| read::<Program>(text).unwrap().spec(Environment::Unverified);
        assert_eq!(prepare("{}").unwrap(), (None, None));
        for request in [
            "{ args = { 'sh' } }",
            "{ cwd = '~/src' }",
            "{ set_environment_variables = { X = '1' } }",
        ] {
            assert!(prepare(request).unwrap_err().to_string().contains(UPDATE_RELAY));
        }
        let (spec, _) =
            prepare("{ args = { 'sh' }, set_environment_variables = { PATH = '/bin' } }").unwrap();
        let spec = spec.unwrap();
        assert_eq!(spec.env.len(), 2);
        assert_eq!(spec.env[0], thinkterm_proto::EnvVar::HOST_BASE);
        assert_eq!(spec.env[1].key, b"PATH");
        assert_eq!(spec.env[1].value, b"/bin");
    }

    #[test]
    fn enter_requires_a_confirmed_paste_before_timeout() {
        let pressed = std::cell::Cell::new(false);
        let enter = || async { pressed.set(true); Ok(()) };
        let refused = async { Err(anyhow!("input queue full")) };
        assert!(smol::block_on(paste_then_enter(refused, enter())).is_err());
        assert!(!pressed.get());
        let timeout = read::<WaitOptions>("{ timeout = 0.01 }").unwrap();
        let status = smol::block_on(within(timeout, async {
            paste_then_enter(std::future::pending(), enter()).await?;
            Ok((Some(0), None))
        })).unwrap();
        assert_eq!(status.1.as_deref(), Some("timed out"));
        assert!(!pressed.get());
        smol::block_on(paste_then_enter(async { Ok(()) }, enter())).unwrap();
        assert!(pressed.get());
    }

    #[test]
    fn a_wait_ends_when_its_time_is_up() {
        let done = || async { Ok((Some(3), None)) };
        let limit = |text| read::<WaitOptions>(text).unwrap();
        let wait = |options, work| smol::block_on(within(options, work)).unwrap();
        assert_eq!(wait(limit("nil"), done()), (Some(3), None));
        assert_eq!(wait(limit("{ timeout = '1m' }"), done()), (Some(3), None));
        for text in [
            "{ timeout = 0.01 }",
            "{ timeout = '0.01s' }",
            "{ timeout = 0 }",
        ] {
            let never = within(limit(text), std::future::pending());
            let (status, why) = smol::block_on(never).unwrap();
            assert_eq!((status, why.as_deref()), (None, Some("timed out")));
        }
        for text in [
            "{ timeout = -1 }",
            "{ timeout = 'soon' }",
            "{ timeout = 1/0 }",
        ] {
            assert!(smol::block_on(within(limit(text), done())).is_err());
        }
    }

    #[test]
    fn why_a_program_was_not_started_gives_no_secrets_away() {
        let missing = RequiredCwdUnavailable {
            dir: "/no/such".into(),
            kind: ErrorKind::NotFound,
            detail: "No such file".to_string(),
        };
        let asked = "Spawning in domain `local`: command=Some(envs: KEY=secret) cwd=None";
        for (server, script) in [
            (format!("{asked}: {missing}"), "/no/such: No such file"),
            (
                format!("{asked}: no more ptys"),
                "not started: no more ptys",
            ),
            ("No space for split!".to_string(), "No space for split!"),
        ] {
            assert_eq!(not_started(anyhow!(server)).to_string(), script);
        }
    }
}
