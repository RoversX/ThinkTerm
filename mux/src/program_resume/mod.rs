//! OSC 7577, the Program Resume Protocol: a program in a pane says how to
//! start it again, and when the pane comes back after the terminal ends --
//! its Thread's layout restored, after a quit, a restart, a crash or a
//! power cut -- that command runs in it again.
//!
//! This runs where the pane lives: the GUI's own mux for its local panes, a
//! session server for everything it hosts. Each pane of a plain local
//! domain gets a token of its own in its first process's environment
//! ([`TOKEN_ENV`]); a report counts only signed with it, so text that only
//! looks like one -- a file shown, a log tailed, a remote host's output --
//! changes nothing. A report is judged ([`report`]) off the reading thread,
//! checked to come from a process running in the pane as this user, and
//! the pane's record written at once ([`store`]).
//!
//! A record lasts as long as its owner. One whose owner exits goes, unless
//! the terminal ended within [`GRACE`] of it: at a logout or shutdown the
//! program can be told to stop a moment before the terminal is. Once the
//! process is ending ([`shutting_down`]) nothing is removed.
//!
//! Whoever restores a layout names each pane's record in the spawn that
//! stands in for it ([`with_seed`]); that spawn takes the record and starts
//! the pane's shell so that it resumes it ([`launch`]). What it resumed
//! belongs to the program it started, which is not saved again until it has
//! run [`STABLE`] -- or reports, or the terminal ends in good order -- so a
//! command that fails, or brings the terminal down, is not run again.
//!
//! Linux and macOS only ([`supported`]), and off until the switch beside the
//! desktop's settings is turned on (see [`enabled`]): until then no token is
//! given, and nothing is kept.

mod launch;
mod report;
mod store;

pub use report::{clear_sequence, resume_sequence, TOKEN_ENV};
pub use store::name as record_name;

use crate::pane::PaneId;
use crate::{Mux, MuxNotification};
use crossbeam::channel::{unbounded, Receiver, RecvTimeoutError, Sender};
use parking_lot::Mutex;
use portable_pty::CommandBuilder;
use procinfo::ProcessIdentity;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use wezterm_term::Terminal;

/// An owner that exited no longer than this before the terminal ended still
/// counts as running: it was told to stop first.
const GRACE: Duration = Duration::from_secs(2);
/// How often owners are looked at, while there are any.
const CHECK_EVERY: Duration = Duration::from_secs(1);
/// How long a resumed program runs before its record is saved again.
const STABLE: Duration = Duration::from_secs(30);
/// How long a resuming shell may take to reach its first prompt. Its startup
/// files may ask for something; one that never gets there -- that replaces
/// the shell, say -- does not have it tried again.
const STARTUP_LIMIT: Duration = Duration::from_secs(10 * 60);
/// How many looks after its shell started it may find no word of which
/// process a resumed program is before it counts as never started.
const MISSES: u8 = 3;
/// The most records one pane holds.
const MAX_RECORDS: usize = 8;
/// Folders a resuming shell never got to remove go after this long.
const SPAWN_DIR_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// Names a restoring spawn's record, for `LocalDomain::spawn_pane`, which
/// takes it out of the environment before it builds the command.
const SEED_ENV: &str = "THINKTERM_PROGRAM_RESUME";
/// The same, on a command made only to carry the name: the spawn makes it
/// none again.
const BARE_SEED_ENV: &str = "THINKTERM_PROGRAM_RESUME_BARE";
/// The most reports waiting to be judged. They come from text a pane shows,
/// before anything says they are real: past this, one more goes unread, so
/// that a flood of text that only looks like them cannot pile up.
const MAX_QUEUED: usize = 64;

/// Whether programs can be resumed on this system at all: where a pane's
/// shell can be made to start one, and its owner be told from another
/// process given the same id.
pub fn supported() -> bool {
    cfg!(any(target_os = "linux", target_os = "macos"))
}

/// The switch, for this machine alone, as kept output's is: a small file
/// beside the desktop's settings that Settings, `thinkterm cli
/// resume-programs` and the session server all go by.
fn switch_path() -> PathBuf {
    config::native_settings_path().with_file_name("resume-programs")
}

/// Whether programs here are resumed: only once turned on, in Settings or
/// with `thinkterm cli resume-programs on`.
pub fn enabled() -> bool {
    enabled_at(&switch_path())
}

fn enabled_at(switch: &Path) -> bool {
    std::fs::read_to_string(switch).is_ok_and(|text| text.trim() == "on")
}

/// Typed error context added only after the off switch was persisted.
/// A failed read of the switch cannot establish whether the write succeeded.
#[derive(Debug)]
pub struct CleanupFailed;

impl std::fmt::Display for CleanupFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("turned off, but")
    }
}

/// Turn it on or off for this machine. On, panes opened from then on get a
/// token; off removes every record kept here too, and panes started while
/// it was on keep their token, and are ignored. Off and nothing removed is
/// an error that says so: the switch is off all the same.
pub fn set_enabled(on: bool) -> anyhow::Result<()> {
    anyhow::ensure!(
        !on || supported(),
        "resuming programs is not supported on this system"
    );
    set_enabled_at(&switch_path(), on, forget_saved)
}

fn set_enabled_at(
    switch: &Path,
    on: bool,
    cleanup: impl FnOnce() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    if let Some(dir) = switch.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let partial = switch.with_extension("partial");
    std::fs::write(&partial, if on { "on\n" } else { "off\n" })?;
    std::fs::rename(&partial, switch)?;
    if !on {
        cleanup().map_err(|err| err.context(CleanupFailed))?;
    }
    Ok(())
}

/// A record kept on this machine, as `thinkterm cli resume-programs list`
/// shows it.
#[derive(Debug, Clone)]
pub struct SavedRecord {
    pub name: String,
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    pub written: SystemTime,
}

impl SavedRecord {
    /// The command, quoted and with nothing able to disguise it.
    pub fn shown(&self) -> String {
        launch::shown(&self.argv)
    }

    /// The folder it starts in, the same way.
    pub fn shown_cwd(&self) -> Option<String> {
        self.cwd.as_deref().map(launch::spelled)
    }
}

pub fn saved() -> Vec<SavedRecord> {
    store::list(&store::root())
        .into_iter()
        .map(|(name, record, written)| SavedRecord {
            name,
            argv: record.argv,
            cwd: record.cwd,
            written,
        })
        .collect()
}

/// Remove every record kept on this machine: no pane resumes anything,
/// until a program reports again. Each process holding records of its
/// panes drops what was reported before this, too, as it next looks.
pub fn forget_saved() -> anyhow::Result<()> {
    let root = store::root();
    store::discard_all(&root, unix_now())
        .map_err(|err| anyhow::anyhow!("deleting the commands kept in {}: {err:#}", root.display()))
}

static ENDING: AtomicBool = AtomicBool::new(false);

/// The process is ending -- a quit, a logout, the server stopped: from now
/// on no record is removed, and a resumed program not yet saved again is
/// saved, as ending in good order is no failure of it.
pub fn shutting_down() {
    if ENDING.swap(true, Ordering::SeqCst) {
        return;
    }
    let mut registry = registry().lock();
    for pane in registry.values_mut() {
        persist(pane, true);
    }
}

/// A way out that did not end the process after all.
pub fn going_on() {
    ENDING.store(false, Ordering::SeqCst);
}

/// The panes have been handed to a successor: this process ends without
/// removing a record, as the successor holds them now.
pub fn handed_over() {
    ENDING.store(true, Ordering::SeqCst);
}

fn ending() -> bool {
    ENDING.load(Ordering::SeqCst)
}

/// `command`, made to resume the record `name` names, when this machine has
/// it and resumes programs. For a spawn in a local domain, here or in the
/// local session server: the process that spawns it takes the record.
pub fn with_seed(name: Option<&str>, command: Option<CommandBuilder>) -> Option<CommandBuilder> {
    let Some(name) = name else {
        return command;
    };
    if !enabled() || !store::exists(&store::root(), name) {
        return command;
    }
    let (mut command, var) = match command {
        Some(command) => (command, SEED_ENV),
        None => (CommandBuilder::new_default_prog(), BARE_SEED_ENV),
    };
    command.env(var, name);
    Some(command)
}

/// `command`, made only to carry a record's name for a spawn that gave none,
/// has been filled in by a client -- with the shell chosen in Settings,
/// which the session server does not know -- and is now one to run as it
/// is: the name goes on, the command stays.
pub fn filled_in(command: &mut CommandBuilder) {
    if let Some(name) = command
        .get_env(BARE_SEED_ENV)
        .map(|value| value.to_os_string())
    {
        command.env_remove(BARE_SEED_ENV);
        command.env(SEED_ENV, name);
    }
}

/// What a spawn's command named: the record, taken, and whether the command
/// was only carrying the name, and is to be none again.
pub(crate) struct Seed {
    claim: Option<store::Claim>,
    pub bare: bool,
}

/// The record a restoring spawn names, out of its command before that is
/// built, so the shell never sees the variable.
pub(crate) fn take_seed(command: &mut Option<CommandBuilder>) -> Seed {
    take_seed_at(&store::root(), &switch_path(), command)
}

fn take_seed_at(root: &Path, switch: &Path, command: &mut Option<CommandBuilder>) -> Seed {
    let Some(cmd) = command.as_mut() else {
        return Seed {
            claim: None,
            bare: false,
        };
    };
    let named = cmd.get_env(SEED_ENV).map(|value| value.to_os_string());
    let bare = cmd.get_env(BARE_SEED_ENV).map(|value| value.to_os_string());
    cmd.env_remove(SEED_ENV);
    cmd.env_remove(BARE_SEED_ENV);
    let is_bare = bare.is_some();
    let claim = named
        .or(bare)
        .and_then(|name| name.into_string().ok())
        .filter(|_| supported() && enabled_at(switch))
        .and_then(|name| store::claim(root, &name));
    Seed {
        claim,
        bare: is_bare,
    }
}

/// A spawn that resumes a record, ready to start. Its files go with it,
/// unless the pane it made takes them (`attach`): a spawn that failed on the
/// way leaves no command lying in them.
pub(crate) struct Resuming(Option<launch::Prepared>);

impl Resuming {
    /// What the pane shows before its shell starts.
    pub(crate) fn note(&self) -> &[u8] {
        self.0.as_ref().map_or(&[], |prepared| &prepared.note)
    }
}

impl Drop for Resuming {
    fn drop(&mut self) {
        if let Some(prepared) = self.0.take() {
            std::fs::remove_dir_all(&prepared.dir).ok();
        }
    }
}

/// For a spawn in a local domain, `cmd` built: no token it inherited goes
/// on, and the pane gets one of its own when it is a plain local one, this
/// machine resumes programs, and this process does not run as root.
pub(crate) fn issue(cmd: &mut CommandBuilder, plain_local: bool) -> Option<String> {
    cmd.env_remove(TOKEN_ENV);
    if !supported() || !plain_local || is_root() || !enabled() {
        return None;
    }
    let token = report::new_token()?;
    cmd.env(TOKEN_ENV, &token);
    Some(token)
}

/// `cmd`, which now starts the pane's shell, made to resume what `seed`
/// took, when it took something and the pane has a token. A record that
/// cannot be resumed here says why in the log, and is spent all the same.
pub(crate) fn prepare(
    seed: &Seed,
    cmd: &mut CommandBuilder,
    token: Option<&str>,
) -> Option<Resuming> {
    let claim = seed.claim.as_ref()?;
    token?;
    match launch::prepare(&claim.record, cmd, &spawn_root()) {
        Ok(prepared) => Some(Resuming(Some(prepared))),
        Err(why) => {
            log::info!("not resuming {}: {why}", launch::shown(&claim.record.argv));
            None
        }
    }
}

/// The pane exists: what `seed` took has had its turn, whether it resumed
/// it or not. A spawn that fails before this leaves the record for the next.
pub(crate) fn spend(seed: Seed) {
    if let Some(claim) = seed.claim {
        claim.spend();
    }
}

/// Where a resuming shell's files go: this session's runtime folder.
fn spawn_root() -> PathBuf {
    config::RUNTIME_DIR.join("program-resume")
}

/// Reports waiting for the worker, of [`MAX_QUEUED`].
static QUEUED: AtomicUsize = AtomicUsize::new(0);

/// Reports for `pane_id`, from its terminal. Never waits: one too long to
/// count, or one past [`MAX_QUEUED`], goes unread.
pub(crate) fn sink(pane_id: PaneId) -> Box<dyn Fn(Vec<u8>) + Send + Sync> {
    Box::new(move |body| {
        if !admit(&QUEUED, body.len()) {
            return;
        }
        if sender().send(Msg::Report(pane_id, body, unix_now())).is_err() {
            QUEUED.fetch_sub(1, Ordering::SeqCst);
        }
    })
}

/// Whether a report of `len` bytes may wait for the worker, counted in
/// `queued` if so.
fn admit(queued: &AtomicUsize, len: usize) -> bool {
    if len > report::MAX_BODY {
        return false;
    }
    if queued.fetch_add(1, Ordering::SeqCst) >= MAX_QUEUED {
        queued.fetch_sub(1, Ordering::SeqCst);
        return false;
    }
    true
}

/// The pane is about to join the mux, with `token` given to its first
/// process `root`: from now on its reports count. Before it joins, which
/// starts its reader, so that a report made at once is not missed. What
/// `resuming` resumes, if anything, belongs to the pane.
pub(crate) fn attach(
    pane_id: PaneId,
    token: String,
    root: Option<u32>,
    resuming: Option<Resuming>,
) {
    install_listener();
    let pending = resuming
        .and_then(|mut resuming| resuming.0.take())
        .map(|prepared| Pending {
            record: prepared.record,
            dir: prepared.dir,
            since: Instant::now(),
            misses: None,
        });
    let pane = PaneResume::new(
        token,
        root,
        record_name(Mux::get().runtime_server_id(), pane_id),
        store::root(),
        switch_path(),
        pending,
    );
    registry().lock().insert(pane_id, pane);
    sender().send(Msg::Wake).ok();
}

/// The pane `attach`ed never joined the mux after all: it is forgotten, and
/// what it was to resume goes.
pub(crate) fn detach(pane_id: PaneId) {
    let gone = registry().lock().remove(&pane_id);
    if let Some(mut pane) = gone {
        forget_pending(&mut pane);
    }
}

/// Everything about one pane's resuming a successor needs to go on with
/// it, the token included, for a handover between two servers. Not
/// printable: the token goes nowhere else.
#[derive(Clone, Serialize, Deserialize)]
pub struct Handover {
    token: String,
    root: Option<u32>,
    records: Vec<HandedRecord>,
    last_accepted: Vec<(u32, u64)>,
    pending: Option<HandedPending>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct HandedRecord {
    pid: u32,
    start: u64,
    ancestors: Vec<u32>,
    record: store::Record,
    unconfirmed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct HandedPending {
    record: store::Record,
    dir: PathBuf,
    started: bool,
}

/// What `pane_id` holds, for its successor, once its reader is paused: what
/// the reader passed on before that counts first.
pub fn hand_over(pane_id: PaneId) -> Option<Handover> {
    flush();
    let registry = registry().lock();
    let pane = registry.get(&pane_id)?;
    Some(Handover {
        token: pane.token.clone(),
        root: pane.root,
        records: pane
            .records
            .iter()
            .map(|live| HandedRecord {
                pid: live.pid,
                start: live.start,
                ancestors: live.ancestors.clone(),
                record: live.record.clone(),
                unconfirmed: live.unconfirmed_until.is_some(),
            })
            .collect(),
        last_accepted: pane.last_accepted.iter().map(|(k, v)| (*k, *v)).collect(),
        pending: pane.pending.as_ref().map(|pending| HandedPending {
            record: pending.record.clone(),
            dir: pending.dir.clone(),
            started: pending.misses.is_some(),
        }),
    })
}

/// Take over `pane_id`, handed over with `handover`: its terminal sends
/// reports here, and its record is written again by this process.
pub fn take_over(pane_id: PaneId, handover: Handover, terminal: &mut Terminal) {
    terminal.set_program_resume_sink(sink(pane_id));
    install_listener();
    let now = Instant::now();
    let pending = handover.pending.map(|pending| Pending {
        record: pending.record,
        dir: pending.dir,
        since: now,
        misses: pending.started.then_some(0),
    });
    let mut pane = PaneResume::new(
        handover.token,
        handover.root,
        record_name(Mux::get().runtime_server_id(), pane_id),
        store::root(),
        switch_path(),
        pending,
    );
    pane.last_accepted = handover.last_accepted.into_iter().collect();
    for handed in handover.records {
        let seq = pane.next_seq();
        pane.records.push(Live {
            pid: handed.pid,
            start: handed.start,
            ancestors: handed.ancestors,
            record: handed.record,
            seq,
            unconfirmed_until: handed.unconfirmed.then(|| now + STABLE),
            gone_since: None,
        });
    }
    // Nothing written yet by this process: what stands is written again,
    // under this process's name for it, and fresh for the pruning a new
    // process starts with.
    persist(&mut pane, ending());
    registry().lock().insert(pane_id, pane);
    sender().send(Msg::Wake).ok();
}

/// One pane's resuming.
struct PaneResume {
    token: String,
    /// The pane's first process.
    root: Option<u32>,
    /// Its record's name on disk.
    name: String,
    /// What its programs reported and still stands.
    records: Vec<Live>,
    last_accepted: HashMap<u32, u64>,
    /// What a restore started in it, until the program is found.
    pending: Option<Pending>,
    /// What its file holds.
    written: Option<store::Record>,
    /// Where records are kept.
    store: PathBuf,
    /// The switch, read as each change is written: off, nothing is.
    switch: PathBuf,
    next_seq: u64,
}

impl PaneResume {
    fn new(
        token: String,
        root: Option<u32>,
        name: String,
        store: PathBuf,
        switch: PathBuf,
        pending: Option<Pending>,
    ) -> Self {
        Self {
            token,
            root,
            name,
            records: vec![],
            last_accepted: HashMap::new(),
            pending,
            written: None,
            store,
            switch,
            next_seq: 0,
        }
    }

    fn next_seq(&mut self) -> u64 {
        self.next_seq += 1;
        self.next_seq
    }

    /// What the pane would be resumed with: of records whose owners are not
    /// one another's ancestors, the last reported; an ancestor's over its
    /// descendant's. Nothing while the program a restore started is still
    /// settling, unless the process is ending.
    fn preferred(&self, ending: bool) -> Option<store::Record> {
        let top = self
            .records
            .iter()
            .filter(|live| {
                !self
                    .records
                    .iter()
                    .any(|other| other.pid != live.pid && live.ancestors.contains(&other.pid))
            })
            .max_by_key(|live| live.seq);
        match top {
            Some(live) if live.unconfirmed_until.is_none() || ending => Some(live.record.clone()),
            Some(_) => None,
            None if ending => self.pending.as_ref().map(|pending| pending.record.clone()),
            None => None,
        }
    }
}

/// A record a report made, or one a restore resumed and found running.
struct Live {
    pid: u32,
    /// When its owner started, to tell it from a later process given its id.
    start: u64,
    /// The owner's parent, its parent, and so on up to the pane's first
    /// process.
    ancestors: Vec<u32>,
    record: store::Record,
    seq: u64,
    /// A resumed program's, not saved again before this.
    unconfirmed_until: Option<Instant>,
    /// When its owner was first found gone.
    gone_since: Option<Instant>,
}

/// A record a restore is resuming, before the program is found.
struct Pending {
    record: store::Record,
    /// The shell removes it as it starts the program, which writes its
    /// process id beside it ([`launch::pid_file`]).
    dir: PathBuf,
    since: Instant,
    /// Once started: how many looks in a row found no word of which
    /// process the program is.
    misses: Option<u8>,
}

fn registry() -> &'static Mutex<HashMap<PaneId, PaneResume>> {
    static REGISTRY: OnceLock<Mutex<HashMap<PaneId, PaneResume>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

enum Msg {
    Report(PaneId, Vec<u8>, u64),
    Removed(PaneId),
    Wake,
    /// Answered once everything sent before it is done with.
    Flush(Sender<()>),
}

/// Wait, a moment at most, for the worker to be done with what was sent to
/// it so far.
fn flush() {
    let (done, finished) = crossbeam::channel::bounded(1);
    if sender().send(Msg::Flush(done)).is_ok() {
        finished.recv_timeout(Duration::from_secs(2)).ok();
    }
}

fn sender() -> &'static Sender<Msg> {
    static SENDER: OnceLock<Sender<Msg>> = OnceLock::new();
    SENDER.get_or_init(|| {
        let (tx, rx) = unbounded();
        if let Err(err) = std::thread::Builder::new()
            .name("program-resume".into())
            .spawn(move || run(rx))
        {
            log::error!("starting the program resume thread: {err:#}");
        }
        tx
    })
}

/// Panes leaving the mux leave the registry: a pane closed on purpose takes
/// its record with it.
fn install_listener() {
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    if let Some(mux) = Mux::try_get() {
        mux.subscribe(|notification| {
            if let MuxNotification::PaneRemoved(pane_id) = notification {
                sender().send(Msg::Removed(pane_id)).ok();
            }
            true
        });
    }
}

fn run(rx: Receiver<Msg>) {
    prune();
    // Records of panes that went, removed once it is clear the terminal did
    // not end with them.
    let mut removals: Vec<(PathBuf, String, Instant)> = vec![];
    let mut checked = Instant::now();
    loop {
        let watching =
            !removals.is_empty() || registry().lock().values().any(PaneResume::needs_watching);
        let msg = if watching {
            match rx.recv_timeout(CHECK_EVERY) {
                Ok(msg) => Some(msg),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else {
            match rx.recv() {
                Ok(msg) => Some(msg),
                Err(_) => return,
            }
        };
        match msg {
            Some(Msg::Report(pane_id, body, at)) => {
                QUEUED.fetch_sub(1, Ordering::SeqCst);
                receive(pane_id, &body, at);
            }
            Some(Msg::Removed(pane_id)) => {
                let gone = registry().lock().remove(&pane_id);
                if let Some(mut pane) = gone {
                    forget_pending(&mut pane);
                    if pane.written.is_some() && !ending() {
                        removals.push((pane.store, pane.name, Instant::now() + GRACE));
                    }
                }
            }
            Some(Msg::Flush(done)) => {
                done.send(()).ok();
            }
            Some(Msg::Wake) | None => {}
        }
        if checked.elapsed() >= CHECK_EVERY {
            checked = Instant::now();
            check_owners();
        }
        let now = Instant::now();
        removals.retain(|(store, name, at)| {
            if *at > now {
                return true;
            }
            // Ended in the meantime: the pane went with the terminal, and
            // its record stays for the restore.
            if !ending() {
                store::remove(store, name);
            }
            false
        });
    }
}

impl PaneResume {
    fn needs_watching(&self) -> bool {
        !self.records.is_empty() || self.pending.is_some()
    }
}

/// What nobody will restore: records older than a month, and folders of
/// resuming shells that never started.
fn prune() {
    let now = SystemTime::now();
    store::prune(&store::root(), now);
    let Ok(entries) = std::fs::read_dir(spawn_root()) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let old = metadata
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age > SPAWN_DIR_AGE);
        if !old {
            continue;
        }
        // A folder, or the file a started program left beside it.
        if metadata.is_dir() {
            std::fs::remove_dir_all(entry.path()).ok();
        } else {
            std::fs::remove_file(entry.path()).ok();
        }
    }
}

fn receive(pane_id: PaneId, body: &[u8], at: u64) {
    if !enabled() {
        return;
    }
    let mut registry = registry().lock();
    if let Some(pane) = registry.get_mut(&pane_id) {
        judge_into(pane_id, pane, body, at, ending());
    }
}

/// What a report received at `at` makes of `pane`'s records.
fn judge_into(pane_id: PaneId, pane: &mut PaneResume, body: &[u8], at: u64, ending: bool) {
    let verdict = report::judge(body, &pane.token, at, |pid| {
        pane.last_accepted.get(&pid).copied()
    });
    match verdict {
        report::Verdict::Ignored(why) => {
            log::debug!("pane {pane_id}: program resume report ignored: {why}");
        }
        report::Verdict::Rejected { owner, why } => {
            log::info!("pane {pane_id}: program resume report rejected: {why}");
            if let Some(owner) = owner {
                pane.records.retain(|live| live.pid != owner);
                persist(pane, ending);
            }
        }
        report::Verdict::Clear { pid, time } => {
            accepted(pane, pid, time, at);
            pane.records.retain(|live| live.pid != pid);
            // The program a restore started, clearing before it was found:
            // what it was started with is not saved again either.
            let root = pane.root;
            if pane.pending.as_ref().is_some_and(|pending| {
                started(pending) && started_pid(pending, root).map_or(true, |it| it == pid)
            }) {
                forget_pending(pane);
            }
            persist(pane, ending);
        }
        report::Verdict::Resume {
            pid,
            time,
            argv,
            cwd,
        } => {
            let (start, ancestors) = match owner_in(pane.root, pid) {
                Ok(owner) => owner,
                Err(why) => {
                    log::info!("pane {pane_id}: program resume report rejected: {why}");
                    pane.records.retain(|live| live.pid != pid);
                    persist(pane, ending);
                    return;
                }
            };
            let (cwd, cwd_from_report) = match cwd {
                Some(cwd) => (Some(cwd), true),
                // Where the program is, read now: the next source in line,
                // held to what a reported one is.
                None => (
                    procinfo::LocalProcessInfo::current_working_dir(pid)
                        .and_then(|dir| dir.to_str().map(str::to_owned))
                        .filter(|dir| dir.starts_with('/') && !dir.chars().any(char::is_control)),
                    false,
                ),
            };
            let record = store::Record::new(
                euid(),
                argv,
                cwd,
                cwd_from_report,
                Some(pid) == pane.root,
                time,
            );
            accepted(pane, pid, time, at);
            pane.records.retain(|live| live.pid != pid);
            let seq = pane.next_seq();
            pane.records.push(Live {
                pid,
                start,
                ancestors,
                record,
                seq,
                unconfirmed_until: None,
                gone_since: None,
            });
            if pane.records.len() > MAX_RECORDS {
                if let Some(oldest) = pane.records.iter().map(|live| live.seq).min() {
                    pane.records.retain(|live| live.seq != oldest);
                }
            }
            // A program a restore started -- the shell has removed its
            // folder -- reporting for itself: it has the pane now.
            if pane.pending.as_ref().is_some_and(started) {
                forget_pending(pane);
            }
            persist(pane, ending);
        }
    }
}

/// A report of `pid`'s made at `time` was accepted at `at`. Only times still
/// inside the window are kept to hold its reports to: one older than that
/// could not be accepted again anyway.
fn accepted(pane: &mut PaneResume, pid: u32, time: u64, at: u64) {
    pane.last_accepted.insert(pid, time);
    pane.last_accepted
        .retain(|_, time| time.saturating_add(report::WINDOW_SECS) >= at);
}

/// Whether the shell has started what `pending` resumes: it removes the
/// folder as it does.
fn started(pending: &Pending) -> bool {
    pending.misses.is_some() || !pending.dir.exists()
}

/// The program `pending` started, once it has said which it is: the pane's
/// first process when it replaced the shell, else the process that wrote
/// its id beside the folder as it started.
fn started_pid(pending: &Pending, root: Option<u32>) -> Option<u32> {
    if pending.record.first {
        return root;
    }
    std::fs::read_to_string(launch::pid_file(&pending.dir))
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Done with what a restore started in `pane`, its files with it.
fn forget_pending(pane: &mut PaneResume) {
    if let Some(pending) = pane.pending.take() {
        std::fs::remove_dir_all(&pending.dir).ok();
        std::fs::remove_file(launch::pid_file(&pending.dir)).ok();
    }
}

/// `pid` runs in the pane whose first process is `root`, as this user:
/// when it started, and its ancestors up to `root`.
fn owner_in(root: Option<u32>, pid: u32) -> Result<(u64, Vec<u32>), &'static str> {
    let root = root.ok_or("the pane has no first process")?;
    let owner = ProcessIdentity::of(pid).ok_or("its owner is not running")?;
    if owner.uid != euid() {
        return Err("its owner runs as another user");
    }
    let mut ancestors = vec![];
    let mut at = owner;
    for _ in 0..64 {
        if at.pid == root {
            return Ok((owner.start_time, ancestors));
        }
        if at.ppid <= 1 {
            break;
        }
        ancestors.push(at.ppid);
        at = match ProcessIdentity::of(at.ppid) {
            Some(parent) => parent,
            None => break,
        };
    }
    Err("its owner does not run in this pane")
}

fn check_owners() {
    let now = Instant::now();
    let ending = ending();
    let mut registry = registry().lock();
    for pane in registry.values_mut() {
        check_pane(pane, now, ending);
    }
}

/// Look at `pane`'s owners at `now`: one that has exited goes after
/// [`GRACE`], unless the process is ending; a resumed program that has run
/// [`STABLE`] is saved again.
fn check_pane(pane: &mut PaneResume, now: Instant, ending: bool) {
    for live in &mut pane.records {
        let running =
            ProcessIdentity::of(live.pid).is_some_and(|id| id.start_time == live.start);
        if running {
            live.gone_since = None;
            if live.unconfirmed_until.is_some_and(|until| until <= now) {
                live.unconfirmed_until = None;
            }
        } else if live.gone_since.is_none() {
            live.gone_since = Some(now);
        }
    }
    if !ending {
        pane.records.retain(|live| {
            live.gone_since
                .map_or(true, |since| now.duration_since(since) < GRACE)
        });
    }
    look_for_resumed(pane, now, ending);
    persist(pane, ending);
}

/// Follow what a restore started in `pane`. The shell removes its folder as
/// it starts the program, and the program, as it starts, writes its process
/// id beside it -- unless it replaces the shell, as the shell's own process.
/// Only that process is taken for it: one already gone ran a moment and
/// ended, which is no reason to start it again.
fn look_for_resumed(pane: &mut PaneResume, now: Instant, ending: bool) {
    let root = pane.root;
    let Some(pending) = pane.pending.as_mut() else {
        return;
    };
    let found = if !started(pending) {
        if now.duration_since(pending.since) <= STARTUP_LIMIT {
            return;
        }
        None
    } else if let Some(pid) = started_pid(pending, root) {
        Some(pid)
    } else {
        // Started, and not yet said as what: a few looks more.
        let misses = pending.misses.map_or(1, |misses| misses + 1);
        pending.misses = Some(misses);
        if misses < MISSES {
            return;
        }
        None
    };
    let owner = found.and_then(|pid| Some((pid, owner_in(root, pid).ok()?)));
    let Some((pid, (start, ancestors))) = owner else {
        // Ending, what it would resume is kept as it is.
        if !ending {
            forget_pending(pane);
        }
        return;
    };
    let Some(pending) = pane.pending.take() else {
        return;
    };
    std::fs::remove_file(launch::pid_file(&pending.dir)).ok();
    // It reported already: that record is the one.
    if pane.records.iter().any(|live| live.pid == pid) {
        return;
    }
    let seq = pane.next_seq();
    pane.records.push(Live {
        pid,
        start,
        ancestors,
        record: pending.record,
        seq,
        unconfirmed_until: Some(now + STABLE),
        gone_since: None,
    });
}

/// Bring the pane's file in line with what it would be resumed with: none
/// while this machine resumes nothing, and written again when something
/// else removed it meanwhile. What was kept was deleted on purpose -- the
/// switch turned off, `resume-programs clear` -- in this process or another:
/// whatever was reported before that goes too, and only a new report brings
/// a record back.
fn persist(pane: &mut PaneResume, ending: bool) {
    if let Some(cleared) = store::cleared_at(&pane.store) {
        pane.records.retain(|live| live.record.time > cleared);
        if pane
            .pending
            .as_ref()
            .is_some_and(|pending| pending.record.time <= cleared)
        {
            forget_pending(pane);
        }
    }
    let want = if enabled_at(&pane.switch) {
        pane.preferred(ending)
    } else {
        None
    };
    let removed = pane.written.is_some() && !store::exists(&pane.store, &pane.name);
    if want == pane.written && !removed {
        return;
    }
    match &want {
        Some(record) => {
            if let Err(err) = store::write(&pane.store, &pane.name, record) {
                log::warn!(
                    "saving the record of {}: {err:#}",
                    launch::shown(&record.argv)
                );
                return;
            }
        }
        None => store::remove(&pane.store, &pane.name),
    }
    pane.written = want;
}

fn euid() -> u32 {
    #[cfg(unix)]
    {
        unsafe { libc::geteuid() }
    }
    #[cfg(not(unix))]
    {
        0
    }
}

fn is_root() -> bool {
    cfg!(unix) && euid() == 0
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or_default()
}

// They follow real processes, which only Linux and macOS tell apart here.
#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests;
