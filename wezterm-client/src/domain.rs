use crate::client::{Client, ClientConnectionPhase, WaitingPushes};
use crate::pane::{remote_server_identity_matches, ClientPane};
use anyhow::{anyhow, bail, Context};
use async_trait::async_trait;
use codec::{ListPanesResponse, SpawnV2, SplitPane};
use config::keyassignment::SpawnTabDomain;
use config::{SshDomain, TlsDomainClient, UnixDomain};
use futures::channel::oneshot;
use mux::command_spec::{CommandSpec, CommandSpecExt};
use mux::connui::{ConnectionUI, ConnectionUIParams};
use mux::domain::{alloc_domain_id, Domain, DomainId, DomainState, SplitSource};
use mux::pane::{Pane, PaneId};
use mux::ssh::{SshConnectionConfig, StoredPasswords};
use mux::tab::{SplitRequest, StackFocus, Tab, TabId};
use mux::window::{Window, WindowId};
use mux::{Mux, MuxNotification};
use portable_pty::CommandBuilder;
use promise::spawn::spawn_into_new_thread;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use wezterm_term::TerminalSize;

const MIN_PUSH_RESYNC_GAP: Duration = Duration::from_millis(500);

/// How long after a reattach the agents and programs are asked for once
/// more (see `reattach`).
const REATTACH_RECHECK: Duration = Duration::from_secs(4);

/// What the server last said of each remote pane -- its agent's status, its
/// program -- by remote pane id, and in what order: each push, and each
/// snapshot asked for, is numbered from one count.
/// Pushes and snapshots asked for (`fetch_agent_statuses`) are applied in
/// tasks of their own, either one first; a snapshot does not undo a push
/// that came while it was on its way, which is the later word, nor one asked
/// for after it (a reattach's second look beside a resync, say), which the
/// server answered later.
struct RemoteMirror<T> {
    latest: HashMap<PaneId, T>,
    /// The number of the last push or snapshot asked for.
    pushes: u64,
    /// The number of each pane's last push.
    pushed: HashMap<PaneId, u64>,
    /// Where the pushes stood when the latest snapshot taken was asked for.
    applied: u64,
}

impl<T> Default for RemoteMirror<T> {
    fn default() -> Self {
        Self {
            latest: HashMap::new(),
            pushes: 0,
            pushed: HashMap::new(),
            applied: 0,
        }
    }
}

impl<T: Clone> RemoteMirror<T> {
    /// A push for `pane`: what it says now, or nothing (`None`).
    fn record(&mut self, pane: PaneId, value: Option<T>) {
        self.pushes += 1;
        self.pushed.insert(pane, self.pushes);
        match value {
            Some(value) => self.latest.insert(pane, value),
            None => self.latest.remove(&pane),
        };
    }

    fn get(&self, pane: PaneId) -> Option<T> {
        self.latest.get(&pane).cloned()
    }

    fn clear(&mut self) {
        self.latest.clear();
        self.pushed.clear();
    }

    /// A number of its own for a snapshot about to be asked for, after every
    /// push so far: two snapshots asked for with no push between them are
    /// still told apart, the later one the newer.
    fn mark(&mut self) -> u64 {
        self.pushes += 1;
        self.pushes
    }

    /// `snapshot`, asked for at `mark`, as what the server says now, but
    /// for the panes pushed since: their push stands. Gives that back. One
    /// asked for before a snapshot taken already is older than it, and is
    /// not taken: what stands is given back as it is.
    fn take_snapshot(&mut self, mut snapshot: HashMap<PaneId, T>, mark: u64) -> HashMap<PaneId, T> {
        if mark < self.applied {
            return self.latest.clone();
        }
        self.applied = mark;
        for (pane, at) in &self.pushed {
            if *at > mark {
                match self.latest.get(pane) {
                    Some(value) => snapshot.insert(*pane, value.clone()),
                    None => snapshot.remove(pane),
                };
            }
        }
        // Older pushes count for no snapshot asked for from now on.
        self.pushed.retain(|_, at| *at > mark);
        self.latest = snapshot.clone();
        snapshot
    }
}

#[derive(Debug, thiserror::Error)]
#[error("mux attachment request did not complete within {0:?}")]
pub(crate) struct AttachTimeout(Duration);

/// What went wrong with an attach, in words for the log. The error itself may
/// hold a domain's name, a host's address or the server's own text: the
/// connection UI shows it, and the log has it at Debug alone.
pub fn attach_failure(err: &anyhow::Error) -> &'static str {
    use crate::client::{
        IncompatibleVersionError, RemoteInstallDeclined, RemoteMuxMissing, RemoteMuxNotFound,
        RemoteMuxNotRunning, VersionHandshakeStalled,
    };
    let kind = thinkterm_quic::diagnostics::failure_kind(err);
    err.chain()
        .find_map(|cause| {
            if cause.is::<AttachTimeout>() || cause.is::<VersionHandshakeStalled>() {
                Some("request timed out")
            } else if cause.is::<RemoteMuxNotRunning>() {
                Some("no session server is running there")
            } else if cause.is::<RemoteMuxMissing>()
                || cause.is::<RemoteMuxNotFound>()
                || cause.is::<RemoteInstallDeclined>()
            {
                Some("no ThinkTerm there")
            } else if cause.is::<IncompatibleVersionError>() {
                Some("another version there")
            } else if cause.is::<mux::ssh::AuthCancelledError>() {
                Some("sign-in cancelled")
            } else if cause.is::<mux::ssh::StoredPasswordRefused>() {
                Some("stored password refused")
            } else if cause.is::<wezterm_ssh::HostVerificationFailed>()
                || cause.is::<wezterm_ssh::HostIdentityUnavailable>()
            {
                Some("host key mismatch")
            } else {
                None
            }
        })
        .unwrap_or(kind)
}

async fn with_attach_timeout<T>(
    operation: impl Future<Output = anyhow::Result<T>>,
    timeout: Duration,
) -> anyhow::Result<T> {
    smol::future::or(operation, async {
        smol::Timer::after(timeout).await;
        Err(AttachTimeout(timeout).into())
    })
    .await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResyncOutcome {
    Applied,
    /// A structure mutation owns the authoritative mapping update and will
    /// enqueue its own catch-up resync when its guard is dropped.
    Deferred,
    NoClient,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SharedResyncCompletion {
    generation: u64,
    outcome: ResyncOutcome,
}

type SharedResyncResult = Result<SharedResyncCompletion, Arc<str>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResyncRequestKind {
    Immediate,
    FreshAfter(u64),
    MutationCatchup,
    Background,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct QueuedResync {
    generation: u64,
    not_before: Instant,
    run_after_deferred: bool,
}

struct ResyncWaiter {
    generation: u64,
    sender: oneshot::Sender<SharedResyncResult>,
}

struct ResyncTicket {
    joined_existing: bool,
    receiver: oneshot::Receiver<SharedResyncResult>,
}

enum ResyncDriverAction {
    Stop,
    Wait {
        delay: Duration,
        wake: oneshot::Receiver<()>,
    },
    Run(u64),
}

struct ResyncCoordinatorState {
    next_generation: u64,
    active_generation: Option<u64>,
    queued: Option<QueuedResync>,
    last_started_at: Option<Instant>,
    driver_running: bool,
    timer_wake: Option<oneshot::Sender<()>>,
    waiters: Vec<ResyncWaiter>,
}

impl Default for ResyncCoordinatorState {
    fn default() -> Self {
        Self {
            next_generation: 1,
            active_generation: None,
            queued: None,
            last_started_at: None,
            driver_running: false,
            timer_wake: None,
            waiters: Vec::new(),
        }
    }
}

impl ResyncCoordinatorState {
    fn allocate(&mut self, not_before: Instant, run_after_deferred: bool) -> u64 {
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        self.queued = Some(QueuedResync {
            generation,
            not_before,
            run_after_deferred,
        });
        generation
    }

    fn request(
        &mut self,
        kind: ResyncRequestKind,
        now: Instant,
    ) -> (ResyncTicket, bool, Option<oneshot::Sender<()>>) {
        let mut joined_existing = false;
        let mut wake = None;
        let generation = match kind {
            ResyncRequestKind::Immediate => {
                if let Some(generation) = self.active_generation {
                    joined_existing = true;
                    generation
                } else if let Some(queued) = self.queued.as_mut() {
                    if queued.not_before > now {
                        queued.not_before = now;
                        wake = self.timer_wake.take();
                    }
                    queued.generation
                } else {
                    self.allocate(now, false)
                }
            }
            ResyncRequestKind::FreshAfter(after) => {
                if let Some(generation) = self.active_generation.filter(|g| *g > after) {
                    generation
                } else if let Some(queued) = self.queued.as_mut().filter(|q| q.generation > after) {
                    if queued.not_before > now {
                        queued.not_before = now;
                        wake = self.timer_wake.take();
                    }
                    queued.generation
                } else {
                    self.allocate(now, false)
                }
            }
            ResyncRequestKind::MutationCatchup => {
                if let Some(queued) = self.queued.as_mut() {
                    queued.not_before = now;
                    queued.run_after_deferred = true;
                    wake = self.timer_wake.take();
                    queued.generation
                } else {
                    self.allocate(now, true)
                }
            }
            ResyncRequestKind::Background => {
                if let Some(queued) = self.queued {
                    queued.generation
                } else {
                    let not_before = self
                        .last_started_at
                        .map(|started| started + MIN_PUSH_RESYNC_GAP)
                        .unwrap_or(now)
                        .max(now);
                    self.allocate(not_before, false)
                }
            }
        };

        let (sender, receiver) = oneshot::channel();
        self.waiters.push(ResyncWaiter { generation, sender });
        let start_driver = !self.driver_running;
        self.driver_running = true;
        (
            ResyncTicket {
                joined_existing,
                receiver,
            },
            start_driver,
            wake,
        )
    }

    fn next_action(&mut self, now: Instant) -> ResyncDriverAction {
        debug_assert!(self.active_generation.is_none());
        let Some(queued) = self.queued else {
            self.driver_running = false;
            self.timer_wake = None;
            return ResyncDriverAction::Stop;
        };
        if queued.not_before > now {
            let (wake, receiver) = oneshot::channel();
            self.timer_wake = Some(wake);
            return ResyncDriverAction::Wait {
                delay: queued.not_before.saturating_duration_since(now),
                wake: receiver,
            };
        }

        self.queued = None;
        self.timer_wake = None;
        self.active_generation = Some(queued.generation);
        self.last_started_at = Some(now);
        ResyncDriverAction::Run(queued.generation)
    }

    fn finish(&mut self, generation: u64, result: SharedResyncResult, now: Instant) {
        debug_assert_eq!(self.active_generation, Some(generation));
        self.active_generation = None;

        let deferred = matches!(
            result,
            Ok(SharedResyncCompletion {
                outcome: ResyncOutcome::Deferred,
                ..
            })
        );
        let no_client = matches!(
            result,
            Ok(SharedResyncCompletion {
                outcome: ResyncOutcome::NoClient,
                ..
            })
        );
        let keep_mutation_catchup =
            deferred && self.queued.is_some_and(|queued| queued.run_after_deferred);
        let terminal = no_client || (deferred && !keep_mutation_catchup);
        let failed = result.is_err();
        let mut remaining = Vec::new();
        for waiter in self.waiters.drain(..) {
            if terminal || waiter.generation <= generation {
                let _ = waiter.sender.send(result.clone());
            } else {
                remaining.push(waiter);
            }
        }
        self.waiters = remaining;

        if terminal {
            self.queued = None;
        } else if keep_mutation_catchup {
            if let Some(queued) = self.queued.as_mut() {
                queued.not_before = now;
            }
        } else if failed {
            self.last_started_at = None;
            if let Some(queued) = self.queued.as_mut() {
                queued.not_before = now;
            }
        }
    }

    fn abort(&mut self, reason: Arc<str>) {
        self.active_generation = None;
        self.queued = None;
        self.last_started_at = None;
        self.driver_running = false;
        if let Some(wake) = self.timer_wake.take() {
            let _ = wake.send(());
        }
        for waiter in self.waiters.drain(..) {
            let _ = waiter.sender.send(Err(Arc::clone(&reason)));
        }
    }
}

struct ResyncDriverGuard {
    domain_id: DomainId,
    armed: bool,
}

impl Drop for ResyncDriverGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let Some(mux) = Mux::try_get() else { return };
        let Some(domain) = mux.get_domain(self.domain_id) else {
            return;
        };
        let Some(domain) = domain.downcast_ref::<ClientDomain>() else {
            return;
        };
        domain.resync_coordinator.lock().unwrap().abort(Arc::from(
            "resync coordinator driver stopped before completing",
        ));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachRetryOutcome {
    Attached,
    /// `keep_going` said stop before the domain attached. The ConnectionUI
    /// has been closed and the domain remains detached.
    Cancelled,
    /// The attempt attached, but the user closed its progress tab before the
    /// retry loop could hand the connection back. `attach_with_ui_retry`
    /// detaches it before returning: a transport with no window would
    /// otherwise run invisibly. Callers treat it like `Cancelled`.
    AbandonedAfterAttach,
}

/// What one attach attempt did. "Already attached" is not ours to tear down
/// when the caller's progress tab disappears: another window may own it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttachAttemptOutcome {
    AttachedHere,
    AlreadyAttached,
}

#[derive(Clone, Copy, Debug)]
struct AttachRetryTiming {
    initial_backoff: Duration,
    max_backoff: Duration,
    cancellation_poll: Duration,
}

/// How many times a connect that a person started tries before giving up:
/// the Remote Hosts page and `thinkterm connect`, Reconnect, switching into
/// a disconnected Space, and AttachDomain. Bounded on purpose: a host with
/// no SSH server refuses instantly, and an unbounded loop turns that into an
/// invisible, uncancellable spinner. Attaches the program starts on its own
/// (at login, at startup, or to spawn into a domain) keep their time budget
/// alone: a network still coming up after a wake, such as a VPN, can take
/// longer than five quick tries.
pub const ATTACH_MAX_ATTEMPTS: usize = 5;

/// The attempt number a retry sequence is on, for the progress tab title and
/// the sidebar's connection banner. Atomics because the sidebar paints from
/// the main thread while the retry loop runs on the connection thread.
#[derive(Default)]
struct AttachProgress {
    attempt: std::sync::atomic::AtomicUsize,
    total: std::sync::atomic::AtomicUsize,
}

impl AttachProgress {
    fn begin(&self, attempt: usize, total: Option<usize>) {
        use std::sync::atomic::Ordering;
        self.total.store(total.unwrap_or(0), Ordering::SeqCst);
        self.attempt.store(attempt, Ordering::SeqCst);
    }

    fn clear(&self) {
        use std::sync::atomic::Ordering;
        self.attempt.store(0, Ordering::SeqCst);
        self.total.store(0, Ordering::SeqCst);
    }

    fn current(&self) -> Option<(usize, usize)> {
        use std::sync::atomic::Ordering;
        let attempt = self.attempt.load(Ordering::SeqCst);
        let total = self.total.load(Ordering::SeqCst);
        (attempt > 0 && total > 0).then_some((attempt, total))
    }
}

impl Default for AttachRetryTiming {
    fn default() -> Self {
        Self {
            initial_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(10),
            cancellation_poll: Duration::from_millis(100),
        }
    }
}

/// Errors that retrying cannot fix. Walk the complete error chain so adding
/// context at any layer cannot accidentally turn a fatal error transient.
pub fn is_fatal_attach_error(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<mux::ssh::AuthCancelledError>()
            .is_some()
            // The same stored password would be refused the same way, and
            // the server counts each time.
            || cause
                .downcast_ref::<mux::ssh::StoredPasswordRefused>()
                .is_some()
            || cause
                .downcast_ref::<crate::client::IncompatibleVersionError>()
                .is_some()
            || cause
                .downcast_ref::<wezterm_ssh::HostVerificationFailed>()
                .is_some()
            || cause.is::<wezterm_ssh::HostIdentityUnavailable>()
            // A host with no ThinkTerm stays without one until somebody
            // installs it; trying again would only ask again.
            || cause
                .downcast_ref::<crate::client::RemoteMuxMissing>()
                .is_some()
            || cause
                .downcast_ref::<crate::client::RemoteInstallDeclined>()
                .is_some()
            || cause
                .downcast_ref::<crate::client::RemoteMuxNotFound>()
                .is_some()
            // Started by the person at that computer, not by a retry.
            || cause
                .downcast_ref::<crate::client::RemoteMuxNotRunning>()
                .is_some()
    })
}

async fn wait_attach_backoff(
    keep_going: &mut impl FnMut() -> bool,
    duration: Duration,
    cancellation_poll: Duration,
) -> bool {
    let deadline = Instant::now() + duration;
    loop {
        if !keep_going() {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        smol::Timer::after(
            deadline
                .saturating_duration_since(now)
                .min(cancellation_poll),
        )
        .await;
    }
}

fn next_attach_backoff(current: Duration, maximum: Duration) -> Duration {
    (current * 2).min(maximum)
}

async fn attach_with_retry_loop<Attempt, AttemptFuture, KeepGoing>(
    domain_name: &str,
    ui: ConnectionUI,
    mut attempt: Attempt,
    mut keep_going: KeepGoing,
    max_total: Option<Duration>,
    max_attempts: Option<usize>,
    progress: &AttachProgress,
    timing: AttachRetryTiming,
) -> anyhow::Result<AttachRetryOutcome>
where
    Attempt: FnMut() -> AttemptFuture,
    AttemptFuture: Future<Output = anyhow::Result<AttachAttemptOutcome>>,
    KeepGoing: FnMut() -> bool,
{
    let start = Instant::now();
    let mut backoff = timing.initial_backoff;
    let mut attempt_no = 0usize;
    loop {
        if !keep_going() {
            ui.close();
            return Ok(AttachRetryOutcome::Cancelled);
        }
        attempt_no += 1;
        progress.begin(attempt_no, max_attempts);
        match attempt().await {
            Ok(outcome) => {
                // The user may have closed the progress tab while the
                // transport was finishing. Attaching with no UI leaves the
                // connection running invisibly, so undo it via
                // AbandonedAfterAttach. An already-attached domain belongs
                // to another caller and is left alone.
                if !keep_going() {
                    ui.close();
                    return Ok(match outcome {
                        AttachAttemptOutcome::AttachedHere => {
                            AttachRetryOutcome::AbandonedAfterAttach
                        }
                        AttachAttemptOutcome::AlreadyAttached => AttachRetryOutcome::Cancelled,
                    });
                }
                // ClientDomain::attach_with_ui already closes on success, but
                // owning that invariant here keeps the retry runner correct
                // for tests and any future single-attempt implementation.
                ui.close();
                return Ok(AttachRetryOutcome::Attached);
            }
            Err(err) if is_fatal_attach_error(&err) => return Err(err),
            Err(err) => {
                let why = attach_failure(&err);
                log::debug!("attaching {domain_name}: attempt {attempt_no} failed");
                if max_attempts.is_some_and(|max| attempt_no >= max) {
                    log::error!("attaching failed after {attempt_no} attempt(s): {why}");
                    ui.output_str(&format!(
                        "\r\nGiving up after {attempt_no} attempt(s): {err:#}\r\n"
                    ));
                    return Err(err);
                }
                if max_total.is_some_and(|limit| start.elapsed() + backoff >= limit) {
                    log::error!(
                        "attaching failed after {attempt_no} attempt(s) \
                         within the time budget: {why}"
                    );
                    ui.output_str(&format!(
                        "\r\nGiving up after {attempt_no} attempt(s) (time limit): {err:#}\r\n"
                    ));
                    return Err(err);
                }
                let label = match max_attempts {
                    Some(max) => format!("{attempt_no}/{max}"),
                    None => attempt_no.to_string(),
                };
                log::error!("attaching failed (attempt {label}): {why}; retrying in {backoff:?}");
                ui.output_str(&format!(
                    "Attempt {label} failed. Will retry in {backoff:?}...\n"
                ));
                if !wait_attach_backoff(&mut keep_going, backoff, timing.cancellation_poll).await {
                    ui.close();
                    return Ok(AttachRetryOutcome::Cancelled);
                }
                backoff = next_attach_backoff(backoff, timing.max_backoff);
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FrontendRecoverySlot {
    /// A thin frontend with a single selected terminal, currently the TUI.
    Primary,
    /// A stable native GUI window identity.  This is deliberately not a mux
    /// WindowId: the mux id changes when the native window switches Threads.
    Window(u64),
}

#[derive(Clone, Debug)]
struct ReconnectRecoveryTarget {
    slot: FrontendRecoverySlot,
    workspace: String,
    size: TerminalSize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThinkTermFrontendRecoveryTarget {
    pub slot: FrontendRecoverySlot,
    pub window_id: WindowId,
    pub tab_id: TabId,
}

/// How long a recovery barrier may wait for the frontend before it is
/// released unacknowledged.
const FRONTEND_RECOVERY_DEADLINE: Duration = Duration::from_secs(20);

#[derive(Debug)]
struct FrontendRecoveryBarrier {
    generation: u64,
    pending: HashMap<FrontendRecoverySlot, TabId>,
    /// When the barrier was armed, so the recovery log can say how long
    /// the frontend took to publish its geometry.
    started_at: Instant,
    /// The reattach's hold on push-driven resyncs, kept until the frontend
    /// has published the recovered geometry: a resync in between resized
    /// the very tabs whose geometry the frontend was confirming, and the
    /// confirmation was lost to the newer epoch. Its drop runs whatever
    /// resync was deferred meanwhile.
    _structure: Option<StructureMutationGuard>,
}

impl FrontendRecoveryBarrier {
    fn new(
        generation: u64,
        pending: HashMap<FrontendRecoverySlot, TabId>,
        structure: Option<StructureMutationGuard>,
    ) -> Self {
        Self {
            generation,
            pending,
            started_at: Instant::now(),
            _structure: structure,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrontendRecoveryAck {
    Ignored,
    Pending,
    Complete,
}

fn acknowledge_recovery_target(
    barrier: &mut Option<FrontendRecoveryBarrier>,
    slot: FrontendRecoverySlot,
    local_tab_id: TabId,
    generation: u64,
    current_generation: u64,
) -> FrontendRecoveryAck {
    let Some(active) = barrier.as_mut() else {
        return FrontendRecoveryAck::Ignored;
    };
    if active.generation != generation
        || generation != current_generation
        || active.pending.get(&slot) != Some(&local_tab_id)
    {
        return FrontendRecoveryAck::Ignored;
    }
    active.pending.remove(&slot);
    if active.pending.is_empty() {
        *barrier = None;
        FrontendRecoveryAck::Complete
    } else {
        FrontendRecoveryAck::Pending
    }
}

#[derive(Default)]
struct ServerReplacementMirrors {
    windows_by_workspace: HashMap<String, WindowId>,
    old_tabs: Vec<TabId>,
    /// Local windows this attempt made for remote windows that had no
    /// retained window to rebind into. An attempt that fails after this
    /// point takes them back; the next attempt makes its own.
    created_windows: Vec<WindowId>,
}

/// Take back the local windows one replacement attempt made, when the
/// attempt fails after making them. Nobody else would: they hold tabs, so
/// `prune_dead_windows` keeps them, and a reconnect that took three
/// attempts ended with three copies of every window the retained ones did
/// not cover. The panes in them mirror live panes on the current server,
/// so the local windows go and the remote panes stay.
fn discard_replacement_windows(inner: &ClientInner, windows: &[WindowId]) {
    let mux = Mux::get();
    for window_id in windows {
        let tabs = match mux.get_window(*window_id) {
            Some(window) => window.iter().cloned().collect::<Vec<_>>(),
            None => continue,
        };
        for tab in tabs {
            for pane in tab.iter_all_panes() {
                if pane.domain_id() != inner.local_domain_id {
                    continue;
                }
                if let Some(client_pane) = pane.downcast_ref::<ClientPane>() {
                    client_pane.ignore_next_kill();
                }
            }
        }
        log::info!("discarding local window {window_id} made by a failed reattach attempt");
        mux.kill_window(*window_id);
    }
}

fn pane_node_workspace(node: &mux::tab::PaneNode) -> Option<&str> {
    match node {
        mux::tab::PaneNode::Empty => None,
        mux::tab::PaneNode::Leaf(entry) => Some(entry.workspace.as_str()),
        mux::tab::PaneNode::Stack(stack) => stack
            .panes
            .get(stack.active)
            .or_else(|| stack.panes.first())
            .map(|entry| entry.workspace.as_str()),
        mux::tab::PaneNode::Split { left, right, .. } => {
            pane_node_workspace(left).or_else(|| pane_node_workspace(right))
        }
    }
}

fn thread_id_for_workspace(tree: &codec::ThinkTermTree, workspace: &str) -> Option<String> {
    tree.projects.iter().find_map(|project| {
        project.threads.iter().find_map(|thread| {
            let thread_workspace = thread
                .materialized_workspace_name
                .as_deref()
                .or(thread.planned_workspace_name.as_deref());
            (thread_workspace == Some(workspace)).then(|| thread.id.clone())
        })
    })
}

fn server_runtime_replaced(ready_server_id: Option<&str>, observed_server_id: &str) -> bool {
    ready_server_id.is_some_and(|ready| ready != observed_server_id)
}

fn active_remote_tabs_by_workspace(state: &codec::ThinkTermSessionState) -> HashMap<String, TabId> {
    let mut active = HashMap::new();
    for project in &state.projects {
        for thread in &project.threads {
            let Some(workspace) = thread
                .materialized_workspace_name
                .as_deref()
                .or(thread.planned_workspace_name.as_deref())
            else {
                continue;
            };
            if let Some(tab) = thread
                .tabs
                .iter()
                .find(|tab| tab.is_active)
                .or_else(|| thread.tabs.first())
            {
                active.insert(workspace.to_string(), tab.tab_id);
            }
        }
    }
    active
}

fn accepts_generation(prior: Option<u64>, incoming: u64) -> bool {
    prior.is_none_or(|prior| incoming > prior)
}

fn consistent_remote_tab_id(ids: impl IntoIterator<Item = TabId>) -> Option<TabId> {
    let mut ids = ids.into_iter();
    let first = ids.next()?;
    ids.all(|id| id == first).then_some(first)
}

/// Where a locally mirrored pane came from, as far as the stale-mirror
/// reap in `process_pane_list` is concerned.
#[derive(Clone, Debug, PartialEq, Eq)]
enum MirrorOrigin {
    /// A `ClientPane` of the domain being swept, tagged with the mux
    /// runtime that allocated its remote pane id (`None` when the
    /// connection had not learned a server identity at construction).
    Mirror(Option<String>),
    /// A pane the reap must never touch: another domain's pane, or a
    /// local pane sharing a tab with mirrors.
    Foreign,
}

/// Mirrors whose allocating mux runtime is gone. Their remote pane ids
/// name nothing on the connected server -- worse, a replacement server
/// allocates ids from scratch, so a stale id can collide with someone
/// else's live pane.
///
/// Only a *committed* runtime may condemn anything, which is why both ids
/// are required and must agree. `Client::remote_server_id` flips as soon
/// as version bootstrap succeeds, long before the replacement topology
/// exists; a server push during the replacement's own Ensure calls spawns
/// a resync that reaches here past a connection-generation guard that
/// already matches. Judging against the connected id there would condemn
/// every mirror of the session that is still being rebuilt, and judging
/// against the committed id would condemn the replacement's fresh panes
/// instead. While the two disagree both runtimes' mirrors coexist by
/// design, so the sweep stands down and the replacement machinery owns
/// the teardown.
///
/// Absence of evidence never condemns either: an unidentified runtime on
/// either side keeps the pane, and a response that described no mirrors
/// at all reaps nothing, so a half-started server cannot condemn the
/// whole session.
fn stale_mirrors_to_reap(
    panes: impl IntoIterator<Item = (PaneId, MirrorOrigin)>,
    committed_server_id: Option<&str>,
    connected_server_id: Option<&str>,
    live_mirrors_in_response: usize,
) -> Vec<PaneId> {
    if live_mirrors_in_response == 0
        || committed_server_id.is_none()
        || !remote_server_identity_matches(committed_server_id, connected_server_id)
    {
        return vec![];
    }
    panes
        .into_iter()
        .filter_map(|(pane_id, origin)| match origin {
            MirrorOrigin::Mirror(Some(created))
                if !remote_server_identity_matches(Some(&created), committed_server_id) =>
            {
                Some(pane_id)
            }
            _ => None,
        })
        .collect()
}

fn remote_owner_matches_client(
    owner: Option<&mux::client::ClientId>,
    client_id: &mux::client::ClientId,
) -> bool {
    owner.is_some_and(|owner| owner.same_logical_client(client_id))
}

fn owns_remote_viewport_from_states(
    client_id: &mux::client::ClientId,
    access: Option<&codec::FrontendAccessState>,
    viewport: Option<&codec::ClientViewportState>,
) -> Option<bool> {
    let access = access?;
    match access.mode {
        // Handoff is connection-wide.  A claim made while another tab is
        // active does not publish a fresh viewport snapshot for every tab, so
        // consulting `viewport.access` here can leave those tabs believing an
        // old owner indefinitely.
        codec::FrontendAccessMode::Handoff => Some(remote_owner_matches_client(
            access.owner.as_ref(),
            client_id,
        )),
        // Collaborative mode deliberately keeps one layout owner per tab.
        codec::FrontendAccessMode::TmuxLatest => {
            viewport.map(|state| remote_owner_matches_client(state.owner.as_ref(), client_id))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteFrontendGate {
    Visible,
    Claimable {
        owner: Option<mux::client::ClientId>,
    },
    Connecting,
    Reconnecting,
    Offline,
    Syncing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutomaticRemotePaneResize {
    Live,
    OnRelease,
}

const VIEWPORT_RTT_LIVE_MS: f64 = 80.0;
const VIEWPORT_RTT_ON_RELEASE_MS: f64 = 140.0;
const VIEWPORT_RTT_MIN_SAMPLES: u32 = 3;
const VIEWPORT_RTT_EWMA_ALPHA: f64 = 0.25;
const VIEWPORT_FAILURE_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Debug)]
struct ViewportLatencyState {
    ewma_ms: Option<f64>,
    successful_samples: u32,
    selected: AutomaticRemotePaneResize,
    degraded_until: Option<Instant>,
}

impl Default for ViewportLatencyState {
    fn default() -> Self {
        Self {
            ewma_ms: None,
            successful_samples: 0,
            selected: AutomaticRemotePaneResize::Live,
            degraded_until: None,
        }
    }
}

impl ViewportLatencyState {
    fn record_success(&mut self, elapsed: Duration) {
        let elapsed_ms = elapsed.as_secs_f64() * 1_000.0;
        self.ewma_ms = Some(match self.ewma_ms {
            Some(previous) => {
                previous * (1.0 - VIEWPORT_RTT_EWMA_ALPHA) + elapsed_ms * VIEWPORT_RTT_EWMA_ALPHA
            }
            None => elapsed_ms,
        });
        self.successful_samples = self.successful_samples.saturating_add(1);
    }

    fn record_failure(&mut self, now: Instant) {
        self.selected = AutomaticRemotePaneResize::OnRelease;
        self.degraded_until = now.checked_add(VIEWPORT_FAILURE_COOLDOWN);
    }

    fn choose(&mut self, now: Instant, ready: bool, tardy: bool) -> AutomaticRemotePaneResize {
        if !ready || tardy {
            return AutomaticRemotePaneResize::OnRelease;
        }
        if self.degraded_until.is_some_and(|until| now < until) {
            return AutomaticRemotePaneResize::OnRelease;
        }
        self.degraded_until = None;
        if self.successful_samples < VIEWPORT_RTT_MIN_SAMPLES {
            return AutomaticRemotePaneResize::Live;
        }
        match self.ewma_ms {
            Some(ewma) if ewma <= VIEWPORT_RTT_LIVE_MS => {
                self.selected = AutomaticRemotePaneResize::Live;
            }
            Some(ewma) if ewma >= VIEWPORT_RTT_ON_RELEASE_MS => {
                self.selected = AutomaticRemotePaneResize::OnRelease;
            }
            _ => {}
        }
        self.selected
    }
}

impl RemoteFrontendGate {
    pub fn obscures_terminal(&self) -> bool {
        !matches!(self, Self::Visible)
    }

    pub fn is_claimable(&self) -> bool {
        matches!(self, Self::Claimable { .. })
    }

    pub fn overlay_message(&self) -> Option<(String, String)> {
        match self {
            Self::Visible => None,
            Self::Claimable { owner: Some(owner) } => {
                let hostname = owner.hostname.trim();
                let title = if hostname.is_empty() {
                    "Terminal is being used on another device".to_string()
                } else {
                    format!("Terminal is being used on {hostname}")
                };
                Some((title, "Click or scroll to continue".to_string()))
            }
            Self::Claimable { owner: None } => Some((
                "Terminal is available".to_string(),
                "Click or scroll to take control".to_string(),
            )),
            Self::Connecting => Some((
                "Connecting to terminal…".to_string(),
                "Please wait".to_string(),
            )),
            Self::Reconnecting => Some((
                "Connection lost — Reconnecting…".to_string(),
                "Terminal will resume automatically".to_string(),
            )),
            Self::Offline => Some((
                "Connection offline".to_string(),
                "Reconnect from the sidebar".to_string(),
            )),
            Self::Syncing => Some((
                "Restoring terminal state…".to_string(),
                "Please wait".to_string(),
            )),
        }
    }
}

fn remote_frontend_gate_from_state(
    phase: ClientConnectionPhase,
    access: Option<&codec::FrontendAccessState>,
    client_id: &mux::client::ClientId,
) -> RemoteFrontendGate {
    match phase {
        ClientConnectionPhase::Connecting => RemoteFrontendGate::Connecting,
        ClientConnectionPhase::Registering | ClientConnectionPhase::Reconnecting => {
            RemoteFrontendGate::Reconnecting
        }
        ClientConnectionPhase::Syncing => RemoteFrontendGate::Syncing,
        ClientConnectionPhase::Suspended | ClientConnectionPhase::Detached => {
            RemoteFrontendGate::Offline
        }
        ClientConnectionPhase::Ready => match access {
            None => RemoteFrontendGate::Syncing,
            Some(access) if access.mode == codec::FrontendAccessMode::TmuxLatest => {
                RemoteFrontendGate::Visible
            }
            Some(access) if remote_owner_matches_client(access.owner.as_ref(), client_id) => {
                RemoteFrontendGate::Visible
            }
            Some(access) => RemoteFrontendGate::Claimable {
                owner: access.owner.clone(),
            },
        },
    }
}

#[derive(Clone)]
struct ViewportReport {
    revision: u64,
    viewport: codec::ClientViewport,
}

struct TabViewportReports {
    first_revision: u64,
    // A rejection can reveal an older report again. A recovery that began
    // before the rejected report was sent must still see a different version.
    version: u64,
    accepted: Option<ViewportReport>,
    pending: Option<ViewportReport>,
}

impl TabViewportReports {
    fn latest(&self) -> Option<&ViewportReport> {
        self.pending.as_ref().or(self.accepted.as_ref())
    }
}

#[derive(Default)]
struct ReportedViewports {
    revision: u64,
    tabs: HashMap<TabId, TabViewportReports>,
}

impl ReportedViewports {
    fn sent(&mut self, tab: TabId, viewport: codec::ClientViewport) -> ViewportReport {
        self.revision += 1;
        let report = ViewportReport {
            revision: self.revision,
            viewport,
        };
        let history = self.tabs.entry(tab).or_insert_with(|| TabViewportReports {
            first_revision: report.revision,
            version: report.revision,
            accepted: None,
            pending: None,
        });
        history.version = report.revision;
        history.pending = Some(report.clone());
        report
    }

    // A transport error leaves the latest intent available for recovery.
    // An explicit refusal discards it. ACKs can complete out of order.
    fn replied<T>(&mut self, tab: TabId, report: ViewportReport, result: &anyhow::Result<T>) {
        let Some(history) = self.tabs.get_mut(&tab) else {
            return;
        };
        if report.revision < history.first_revision {
            return; // The runtime or this tab was replaced.
        }
        if let Err(err) = result {
            if !crate::client::RemoteRpcError::is_cause_of(err) {
                return;
            }
        }
        let previous = history.latest().map(|report| report.revision);
        if history
            .pending
            .as_ref()
            .is_some_and(|pending| pending.revision == report.revision)
        {
            history.pending = None;
        }
        if result.is_ok()
            && history
                .accepted
                .as_ref()
                .is_none_or(|accepted| accepted.revision < report.revision)
        {
            history.accepted = Some(report);
        }
        if history.latest().map(|report| report.revision) != previous {
            self.revision += 1;
            history.version = self.revision;
        }
    }

    fn is_current(&self, tab: TabId, revision: u64) -> bool {
        self.tabs
            .get(&tab)
            .is_some_and(|history| history.version == revision)
    }

    fn restored(&mut self, tab: TabId, revision: u64, viewport: Option<codec::ClientViewport>) {
        if !self.is_current(tab, revision) {
            return;
        }
        // A restore supersedes outstanding replies for the old registration,
        // even when the fallback has exactly the same dimensions.
        if let Some(viewport) = viewport {
            self.revision += 1;
            self.tabs.insert(
                tab,
                TabViewportReports {
                    first_revision: self.revision,
                    version: self.revision,
                    accepted: Some(ViewportReport {
                        revision: self.revision,
                        viewport,
                    }),
                    pending: None,
                },
            );
        } else {
            self.tabs.remove(&tab);
        }
    }
}

pub struct ClientInner {
    pub client: Client,
    pub local_domain_id: DomainId,
    pub local_echo_threshold_ms: Option<u64>,
    pub overlay_lag_indicator: bool,
    remote_to_local_window: Mutex<HashMap<WindowId, WindowId>>,
    remote_to_local_tab: Mutex<HashMap<TabId, TabId>>,
    remote_to_local_pane: Mutex<HashMap<PaneId, PaneId>>,
    /// Pushes for remote panes that a resync has yet to mirror here.
    pub(crate) waiting_pushes: WaitingPushes,
    /// The latest agent status the server pushed or served for each
    /// *remote* pane id, retained whether or not a local mirror exists
    /// yet. A mirror that materializes later seeds itself from here
    /// (`ClientPane::new`), which closes the attach-time hole where the
    /// cold-start fetch ran before the panes existed and the push path
    /// had nothing to deliver to — each side assumed the other covered it.
    remote_agent_statuses: Mutex<RemoteMirror<thinkterm_proto::AgentStatus>>,
    /// The same, for the program leading each remote pane's terminal.
    remote_foreground_programs: Mutex<RemoteMirror<thinkterm_proto::ForegroundProgram>>,
    /// Remote panes whose KillPane is on its way. A resync that lands in
    /// between must not mirror them back: the local mirror is gone already,
    /// and a fresh one would get a window of its own.
    pending_kills: Mutex<HashSet<PaneId>>,
    /// Authoritative per-remote-tab viewport ownership pushed by the server.
    remote_viewports: Mutex<HashMap<TabId, codec::ClientViewportState>>,
    /// Connection-wide A/B mode and exclusive handoff owner.
    remote_access: Mutex<Option<codec::FrontendAccessState>>,
    /// Input claims use accepted geometry. Recovery can also replay the
    /// latest report when the transport dropped before its ACK.
    reported_viewports: Mutex<ReportedViewports>,
    /// Frontend-owned recovery intents. GUI windows use independent stable
    /// slots; the TUI overwrites its single Primary slot as selection changes.
    /// This keeps every visible GUI Thread while avoiding eager restoration of
    /// every Thread a TUI visited earlier in its lifetime.
    frontend_recovery_intents: Mutex<HashMap<FrontendRecoverySlot, ReconnectRecoveryTarget>>,
    /// Claims on a tab are coalesced behind one request-scoped async lock. A
    /// second input rechecks ownership after the first request completes.
    frontend_claim_locks: Mutex<HashMap<TabId, Arc<futures::lock::Mutex<()>>>>,
    /// Remote pane-stack id -> stable local pane-stack id. Remote and local
    /// stack ids live in different id spaces; translating (rather than
    /// adopting) avoids collisions with locally-created stacks while keeping
    /// each remote stack's local id stable across resyncs.
    remote_to_local_stack: Mutex<StackIds>,
    pub focused_remote_pane_id: Mutex<Option<PaneId>>,
    /// When we last advised the server of a focus change. Used to discard
    /// stale PaneFocused echoes that would otherwise yank the active tab
    /// and stack away from a newer local selection.
    pub focus_advised_at: Mutex<Option<std::time::Instant>>,
    /// Number of structure-mutating RPCs (spawn/split/stack-tab/move) in
    /// flight. Their responses install the remote<->local mappings; a resync
    /// racing them (the server broadcasts TabAddedToWindow/TabResized while
    /// handling the request) sees the new remote window/tab/pane as unmapped
    /// and materializes a duplicate local mirror of the same remote pane.
    mutations_in_flight: std::sync::atomic::AtomicUsize,
    /// A resync arrived while a mutation was in flight; run one when the
    /// last mutation completes.
    resync_deferred: std::sync::atomic::AtomicBool,
    /// A replacement mux runtime has installed new topology but one or more
    /// frontend slots have not yet confirmed their final local geometry.
    /// Ordinary viewport RPCs never modify this barrier.
    frontend_recovery_barrier: Mutex<Option<FrontendRecoveryBarrier>>,
    /// The mux runtime whose topology and frontend geometry were last fully
    /// committed. `Client::remote_server_id` changes as soon as version
    /// bootstrap succeeds, which is too early: a later Ensure/ListPanes/
    /// viewport failure must continue to be treated as a replacement runtime
    /// on the next retry.
    ready_server_id: Mutex<Option<String>>,
    /// Recovery intent survives a failed replacement attempt even after the
    /// old remote-id maps have been cleared. It is released only when the
    /// frontend acknowledges geometry for the replacement topology.
    pending_recovery_targets: Mutex<HashMap<FrontendRecoverySlot, ReconnectRecoveryTarget>>,
    /// Stable frontend windows retained across replacement retries. Once the
    /// old remote-id maps are cleared, this is what prevents a failed retry
    /// from materializing duplicate native windows on its next attempt.
    pending_recovery_windows: Mutex<HashMap<String, WindowId>>,
    /// Measured end-to-end latency of complete viewport RPCs. GUI Auto mode
    /// consults this once at drag start; it never changes policy mid-drag.
    viewport_latency: Mutex<ViewportLatencyState>,
}

/// RAII scope for a structure-mutating RPC; defers resyncs for its lifetime
/// and schedules the catch-up resync when the last in-flight mutation ends.
#[derive(Debug)]
pub(crate) struct StructureMutationGuard {
    /// Weak, since a guard can live inside the inner it counts for (the
    /// frontend recovery barrier holds one).
    inner: std::sync::Weak<ClientInner>,
}

impl Drop for StructureMutationGuard {
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        if inner.mutations_in_flight.fetch_sub(1, Ordering::SeqCst) == 1
            && inner.resync_deferred.swap(false, Ordering::SeqCst)
        {
            let domain_id = inner.local_domain_id;
            promise::spawn::spawn_into_main_thread(async move {
                let Some(mux) = Mux::try_get() else {
                    return;
                };
                let Some(domain) = mux.get_domain(domain_id) else {
                    return;
                };
                let Some(domain) = domain.downcast_ref::<ClientDomain>() else {
                    return;
                };
                if let Err(err) = domain.resync_after_mutation().await {
                    log::error!("deferred resync for domain {domain_id}: {err:#}");
                }
            })
            .detach();
        }
    }
}

fn remote_move_pane_id(
    target_local_pane_id: PaneId,
    target_remote_pane_id: PaneId,
    source_local_pane_id: PaneId,
    source_remote_pane_id: PaneId,
    expected_domain_id: DomainId,
    source_domain_id: DomainId,
) -> anyhow::Result<PaneId> {
    if source_local_pane_id == target_local_pane_id {
        bail!("cannot split pane {source_local_pane_id} relative to itself");
    }
    if source_domain_id != expected_domain_id {
        bail!(
            "cannot move pane {source_local_pane_id} from domain {source_domain_id} \
             into domain {expected_domain_id}"
        );
    }
    if source_remote_pane_id == target_remote_pane_id {
        bail!(
            "local panes {source_local_pane_id} and {target_local_pane_id} \
             both refer to remote pane {source_remote_pane_id}"
        );
    }
    Ok(source_remote_pane_id)
}

impl ClientInner {
    fn remote_owner_is_self(&self, owner: Option<&mux::client::ClientId>) -> bool {
        remote_owner_matches_client(owner, &self.client.client_id)
    }

    pub fn remote_frontend_gate(&self) -> RemoteFrontendGate {
        let access = self.remote_access_state();
        remote_frontend_gate_from_state(
            self.client.connection_phase(),
            access.as_ref(),
            &self.client.client_id,
        )
    }

    fn remote_to_local_window(&self, remote_window_id: WindowId) -> Option<WindowId> {
        let map = self.remote_to_local_window.lock().unwrap();
        map.get(&remote_window_id).cloned()
    }

    pub(crate) fn expire_stale_mappings(&self) {
        let mux = Mux::get();

        self.remote_to_local_pane
            .lock()
            .unwrap()
            .retain(|_remote_pane_id, local_pane_id| mux.get_pane(*local_pane_id).is_some());

        let track_stacks = !self
            .remote_to_local_stack
            .lock()
            .unwrap()
            .by_remote
            .is_empty();
        let mut live_stacks = HashSet::new();
        self.remote_to_local_tab
            .lock()
            .unwrap()
            .retain(
                |remote_tab_id, local_tab_id| match mux.get_tab(*local_tab_id) {
                    Some(tab) => {
                        for pane in tab.iter_all_panes() {
                            if pane.domain_id() == self.local_domain_id {
                                // The wire has no id for a surviving single-pane
                                // stack. Take every live leaf, including unzoomed
                                // siblings, from the local tree instead.
                                if track_stacks {
                                    live_stacks.extend(
                                        tab.iter_panes_ignoring_zoom()
                                            .into_iter()
                                            .map(|pos| pos.pane_stack_id),
                                    );
                                }
                                return true;
                            }
                        }
                        log::trace!(
                            "expire_stale_mappings: domain: {}. will remove \
                            {remote_tab_id} -> {local_tab_id} tab mapping \
                            because tab contains no panes from this domain",
                            self.local_domain_id,
                        );
                        false
                    }
                    None => false,
                },
            );

        if track_stacks {
            self.remote_to_local_stack
                .lock()
                .unwrap()
                .retain_live(&live_stacks);
        }

        self.remote_to_local_window
            .lock()
            .unwrap()
            .retain(
                |_remote_window_id, local_window_id| match mux.get_window(*local_window_id) {
                    Some(w) => {
                        for tab in w.iter() {
                            for pane in tab.iter_all_panes() {
                                if pane.domain_id() == self.local_domain_id {
                                    return true;
                                }
                            }
                        }
                        false
                    }
                    None => false,
                },
            );
    }

    fn record_remote_to_local_window_mapping(
        &self,
        remote_window_id: WindowId,
        local_window_id: WindowId,
    ) {
        let mut map = self.remote_to_local_window.lock().unwrap();
        map.insert(remote_window_id, local_window_id);
        log::trace!(
            "record_remote_to_local_window_mapping: {} -> {}",
            remote_window_id,
            local_window_id
        );
    }

    fn local_to_remote_tab(&self, local_tab_id: TabId) -> Option<TabId> {
        {
            let map = self.remote_to_local_tab.lock().unwrap();
            for (remote, local) in map.iter() {
                if *local == local_tab_id {
                    return Some(*remote);
                }
            }
        }

        // A replacement runtime installs fresh ClientPanes before the GUI is
        // allowed to publish its recovery viewport.  If a concurrent topology
        // sweep dropped only the tab map, the panes still carry an
        // unambiguous, generation-bound remote tab id. Reconstruct that
        // derived index instead of leaving the frontend permanently stuck in
        // Syncing with `tab ... has no remote mapping`.
        let tab = Mux::get().get_tab(local_tab_id)?;
        let remote_server_id = self.client.remote_server_id();
        let remote_tab_id =
            consistent_remote_tab_id(tab.iter_all_panes().into_iter().filter_map(|pane| {
                pane.downcast_ref::<ClientPane>()
                    .filter(|pane| {
                        pane.domain_id() == self.local_domain_id
                            && pane.belongs_to_remote_server(remote_server_id.as_deref())
                    })
                    .map(ClientPane::remote_tab_id)
            }))?;

        self.record_remote_to_local_tab_mapping(remote_tab_id, local_tab_id);
        log::info!(
            "recovered missing remote tab mapping {remote_tab_id} -> {local_tab_id} from live panes"
        );
        Some(remote_tab_id)
    }

    fn local_to_remote_window(&self, local_window_id: WindowId) -> Option<WindowId> {
        let map = self.remote_to_local_window.lock().unwrap();
        for (remote, local) in map.iter() {
            if *local == local_window_id {
                return Some(*remote);
            }
        }
        None
    }

    /// Record one status into the remote-keyed snapshot (`None` clears).
    /// Called for every AgentStatusChanged push, mapped or not, so a
    /// mirror that materializes later can seed itself; the `None` path is
    /// driven by PaneRemoved on the client side — the server never pushes
    /// an eviction status of its own.
    pub fn record_remote_agent_status(
        &self,
        remote_pane_id: PaneId,
        status: Option<thinkterm_proto::AgentStatus>,
    ) {
        self.remote_agent_statuses
            .lock()
            .unwrap()
            .record(remote_pane_id, status.filter(|s| s.within_budget()));
    }

    /// The last status the server reported for a remote pane, if any.
    pub fn remote_agent_status(
        &self,
        remote_pane_id: PaneId,
    ) -> Option<thinkterm_proto::AgentStatus> {
        self.remote_agent_statuses
            .lock()
            .unwrap()
            .get(remote_pane_id)
    }

    /// Record one foreground program into the remote-keyed snapshot, on
    /// the same terms as [`Self::record_remote_agent_status`].
    pub fn record_remote_foreground_program(
        &self,
        remote_pane_id: PaneId,
        program: Option<thinkterm_proto::ForegroundProgram>,
    ) {
        self.remote_foreground_programs.lock().unwrap().record(
            remote_pane_id,
            program.filter(|program| program.within_budget()),
        );
    }

    /// The last foreground program the server reported for a remote pane.
    pub fn remote_foreground_program(
        &self,
        remote_pane_id: PaneId,
    ) -> Option<thinkterm_proto::ForegroundProgram> {
        self.remote_foreground_programs
            .lock()
            .unwrap()
            .get(remote_pane_id)
    }

    pub fn remote_to_local_pane_id(&self, remote_pane_id: PaneId) -> Option<TabId> {
        let mut pane_map = self.remote_to_local_pane.lock().unwrap();
        let remote_server_id = self.client.remote_server_id();

        if let Some(id) = pane_map.get(&remote_pane_id).copied() {
            let mapping_is_current = Mux::get().get_pane(id).is_some_and(|pane| {
                pane.downcast_ref::<ClientPane>().is_some_and(|pane| {
                    pane.domain_id() == self.local_domain_id
                        && pane.belongs_to_remote_server(remote_server_id.as_deref())
                })
            });
            if mapping_is_current {
                return Some(id);
            }
            log::debug!(
                "discarding stale remote pane mapping {remote_pane_id} -> {id} after mux runtime change"
            );
            pane_map.remove(&remote_pane_id);
        }

        let mux = Mux::get();

        for pane in mux.iter_panes() {
            if pane.domain_id() != self.local_domain_id {
                continue;
            }
            if let Some(pane) = pane.downcast_ref::<ClientPane>() {
                if pane.remote_pane_id() == remote_pane_id
                    && pane.belongs_to_remote_server(remote_server_id.as_deref())
                {
                    let local_pane_id = pane.pane_id();
                    pane_map.insert(remote_pane_id, local_pane_id);
                    return Some(local_pane_id);
                }
            }
        }
        None
    }
    pub fn remove_old_pane_mapping(&self, remote_pane_id: PaneId) {
        let mut pane_map = self.remote_to_local_pane.lock().unwrap();
        pane_map.remove(&remote_pane_id);
    }

    /// Rewrite the stack ids in a remote pane tree from the server's id
    /// space into stable local ids (allocating on first sight). Keeping the
    /// local id stable across resyncs is what lets stack-keyed GUI state
    /// survive `sync_with_pane_tree` rebuilds.
    pub fn translate_remote_stack_ids(&self, node: &mut mux::tab::PaneNode) {
        use mux::tab::PaneNode;
        match node {
            PaneNode::Split { left, right, .. } => {
                self.translate_remote_stack_ids(left);
                self.translate_remote_stack_ids(right);
            }
            PaneNode::Stack(entry) => {
                if let Some(remote_id) = entry.pane_stack_id {
                    let id = local_stack_id(&self.remote_to_local_stack, remote_id, || {
                        // A single pane was a Leaf on the wire. Its first
                        // Stack can already be on screen under a local id.
                        let tab_id = self.remote_to_local_tab_id(entry.panes.first()?.tab_id)?;
                        let tab = Mux::get().get_tab(tab_id)?;
                        let server = self.client.remote_server_id();
                        tab.iter_panes_ignoring_zoom().into_iter().find_map(|pos| {
                            let pane = pos.pane.downcast_ref::<ClientPane>()?;
                            (pane.domain_id() == self.local_domain_id
                                && pane.belongs_to_remote_server(server.as_deref())
                                && entry
                                    .panes
                                    .iter()
                                    .any(|p| p.pane_id == pane.remote_pane_id()))
                            .then_some(pos.pane_stack_id)
                        })
                    });
                    entry.pane_stack_id = Some(id);
                }
            }
            PaneNode::Leaf(_) | PaneNode::Empty => {}
        }
    }

    pub fn remove_old_tab_mapping(&self, remote_tab_id: TabId) {
        let mut tab_map = self.remote_to_local_tab.lock().unwrap();
        let old = tab_map.remove(&remote_tab_id);
        log::trace!("remove_old_tab_mapping: {remote_tab_id} -> {old:?}");
    }

    fn record_remote_to_local_tab_mapping(&self, remote_tab_id: TabId, local_tab_id: TabId) {
        let mut map = self.remote_to_local_tab.lock().unwrap();
        let prior = map.insert(remote_tab_id, local_tab_id);
        log::trace!(
            "record_remote_to_local_tab_mapping: {} -> {} \
             (prior={prior:?}, domain={})",
            remote_tab_id,
            local_tab_id,
            self.local_domain_id,
        );
    }

    pub fn remote_to_local_tab_id(&self, remote_tab_id: TabId) -> Option<TabId> {
        let map = self.remote_to_local_tab.lock().unwrap();
        map.get(&remote_tab_id).copied()
    }

    /// Lease generations are a server process's own counter. A new
    /// connection may be to a new process (a takeover keeps the runtime id
    /// and every pane, a crash brings a replacement), whose counter starts
    /// again below what this client remembers; kept, that memory would
    /// reject every lease update from it, including the one that makes
    /// this client the owner, and the terminal would stay claimable for
    /// good. Forgotten at every (re)connection instead.
    fn forget_lease_generations(&self) {
        self.remote_access.lock().unwrap().take();
        self.remote_viewports.lock().unwrap().clear();
    }

    fn update_remote_viewport(&self, state: codec::ClientViewportState) -> bool {
        let mut states = self.remote_viewports.lock().unwrap();
        if !accepts_generation(
            states.get(&state.tab_id).map(|prior| prior.generation),
            state.generation,
        ) {
            return false;
        }
        states.insert(state.tab_id, state);
        true
    }

    pub fn remote_viewport_state(
        &self,
        remote_tab_id: TabId,
    ) -> Option<codec::ClientViewportState> {
        self.remote_viewports
            .lock()
            .unwrap()
            .get(&remote_tab_id)
            .cloned()
    }

    pub fn owns_remote_viewport(&self, remote_tab_id: TabId) -> Option<bool> {
        let access = self.remote_access_state();
        let viewport = self.remote_viewport_state(remote_tab_id);
        owns_remote_viewport_from_states(&self.client.client_id, access.as_ref(), viewport.as_ref())
    }

    /// Drop connection-scoped state before registering a new transport
    /// generation.  Keep the latest locally-rendered geometry: replaying it
    /// after SetClientId is how the new live session obtains authoritative
    /// access/owner state without claiming ownership or waiting for an
    /// incidental GUI resize.
    fn begin_remote_generation(&self) {
        self.remote_viewports.lock().unwrap().clear();
        *self.remote_access.lock().unwrap() = None;
        self.frontend_claim_locks.lock().unwrap().clear();
        *self.frontend_recovery_barrier.lock().unwrap() = None;
    }

    /// Capture only workspaces for which this frontend actually advertised a
    /// viewport. Every mux client mirrors the server's complete topology, so
    /// using every mirrored window here would eagerly restart background
    /// Threads that this device was not displaying.
    fn reconnect_recovery_targets(&self) -> Vec<ReconnectRecoveryTarget> {
        let mut targets = self
            .frontend_recovery_intents
            .lock()
            .unwrap()
            .values()
            .cloned()
            .collect::<Vec<_>>();
        targets.sort_by_key(|target| target.slot);
        targets
    }

    /// The runtime these bindings named is gone and nothing on the
    /// replacement corresponds to them: forget them before anything is
    /// asked of the new server by an old id. The local mirrors stay until
    /// `reap_dead_runtime_mirrors`.
    fn forget_dead_runtime_bindings(&self) {
        self.pending_recovery_windows.lock().unwrap().clear();
        self.remote_to_local_window.lock().unwrap().clear();
        self.remote_to_local_tab.lock().unwrap().clear();
        self.remote_to_local_pane.lock().unwrap().clear();
        self.remote_to_local_stack.lock().unwrap().clear();
        self.reported_viewports.lock().unwrap().tabs.clear();
        self.remote_agent_statuses.lock().unwrap().clear();
        self.remote_foreground_programs.lock().unwrap().clear();
    }

    /// Kill every local mirror of this domain: the terminals they showed
    /// died with the old runtime. Nothing is sent to the server (the ids
    /// mean nothing there), and the windows left empty are pruned, which
    /// is what makes the GUI rebuild them from its layout store.
    fn reap_dead_runtime_mirrors(&self) {
        let mux = Mux::get();
        let mut dead = Vec::new();
        for pane in mux.iter_panes() {
            if pane.domain_id() != self.local_domain_id {
                continue;
            }
            if let Some(client_pane) = pane.downcast_ref::<ClientPane>() {
                client_pane.ignore_next_kill();
            }
            dead.push(pane.pane_id());
        }
        log::info!(
            "dropping {} mirrors of the replaced session server's terminals",
            dead.len()
        );
        mux.domain_was_detached(self.local_domain_id);
        wake_thinkterm_frontend();
    }

    /// Prepare to bind a fresh mux runtime into the local windows that were
    /// already displaying it. The old tabs stay alive and opaque until the
    /// replacement topology has been installed; they are removed only after
    /// new tabs exist, so the native GUI window is never pruned mid-recovery.
    fn prepare_server_replacement(&self) -> ServerReplacementMirrors {
        let mux = Mux::get();
        let local_windows = self
            .remote_to_local_window
            .lock()
            .unwrap()
            .values()
            .copied()
            .collect::<HashSet<_>>();
        let mut mirrors = ServerReplacementMirrors {
            windows_by_workspace: self.pending_recovery_windows.lock().unwrap().clone(),
            old_tabs: Vec::new(),
            created_windows: Vec::new(),
        };
        for window_id in local_windows {
            let Some(window) = mux.get_window(window_id) else {
                continue;
            };
            mirrors
                .windows_by_workspace
                .entry(window.get_workspace().to_string())
                .or_insert(window_id);
        }
        // Recompute this from all retained windows so a partial prior attempt
        // is cleaned up together with the original mirror after a successful
        // retry.
        for window_id in mirrors.windows_by_workspace.values().copied() {
            if let Some(window) = mux.get_window(window_id) {
                mirrors
                    .old_tabs
                    .extend(window.iter().map(|tab| tab.tab_id()));
            }
        }
        *self.pending_recovery_windows.lock().unwrap() = mirrors.windows_by_workspace.clone();

        self.remote_to_local_window.lock().unwrap().clear();
        self.remote_to_local_tab.lock().unwrap().clear();
        self.remote_to_local_pane.lock().unwrap().clear();
        self.remote_to_local_stack.lock().unwrap().clear();
        self.reported_viewports.lock().unwrap().tabs.clear();
        // The replacement server allocates pane ids from scratch, so the
        // retained statuses describe panes that no longer exist. Left in
        // place they would seed the replacement's mirrors (created before
        // the post-replacement fetch) with the dead server's agents, and
        // its programs.
        self.remote_agent_statuses.lock().unwrap().clear();
        self.remote_foreground_programs.lock().unwrap().clear();
        mirrors
    }

    fn reported_viewports_for_live_tabs(&self) -> Vec<TabId> {
        let live_tabs: HashSet<TabId> = self
            .remote_to_local_tab
            .lock()
            .unwrap()
            .keys()
            .copied()
            .collect();
        let mut reported = self.reported_viewports.lock().unwrap();
        reported.tabs.retain(|tab_id, _| live_tabs.contains(tab_id));
        reported.tabs.keys().copied().collect()
    }

    fn update_remote_access(&self, state: codec::FrontendAccessState) -> bool {
        let mut prior = self.remote_access.lock().unwrap();
        if !accepts_generation(
            prior.as_ref().map(|prior| prior.generation),
            state.generation,
        ) {
            return false;
        }
        *prior = Some(state);
        true
    }

    pub fn remote_access_state(&self) -> Option<codec::FrontendAccessState> {
        self.remote_access.lock().unwrap().clone()
    }

    pub fn has_remote_access(&self) -> Option<bool> {
        let state = self.remote_access_state()?;
        Some(match state.mode {
            codec::FrontendAccessMode::TmuxLatest => true,
            codec::FrontendAccessMode::Handoff => self.remote_owner_is_self(state.owner.as_ref()),
        })
    }

    fn accepted_viewport(&self, tab: TabId) -> Option<codec::ClientViewport> {
        self.reported_viewports
            .lock()
            .unwrap()
            .tabs
            .get(&tab)?
            .accepted
            .as_ref()
            .map(|report| report.viewport.clone())
    }

    /// Re-advertise one viewport after reconnecting to the runtime that
    /// last accepted it. A refusal the server explains is not a failure
    /// of the reattach: the transport is up and the refused geometry is
    /// simply out of date. The entry is retried without its panes, and
    /// if that is refused too it is dropped; the frontend reports the
    /// tab again from its live layout. `Ok(None)` is such a drop. A
    /// transport failure is returned as it is, so the caller still
    /// abandons the generation.
    async fn restore_reported_viewport(
        &self,
        remote_tab_id: TabId,
        live_panes: Option<&HashSet<PaneId>>,
        server_name: &str,
    ) -> anyhow::Result<Option<codec::ClientViewportState>> {
        let Some((revision, viewport)) = self
            .reported_viewports
            .lock()
            .unwrap()
            .tabs
            .get(&remote_tab_id)
            .and_then(|history| Some((history.version, history.latest()?.viewport.clone())))
        else {
            return Ok(None);
        };
        let Some(live_panes) = live_panes else {
            log::warn!(
                "not restoring the viewport of remote tab {remote_tab_id} on {server_name}: \
                 the server no longer lists that tab"
            );
            self.reported_viewports
                .lock()
                .unwrap()
                .restored(remote_tab_id, revision, None);
            return Ok(None);
        };
        let paneless = codec::ClientViewport::Native {
            size: viewport.size(),
            panes: Vec::new(),
        };
        // The recorded viewport first, then the paneless one as a last
        // resort; one already known to be stale skips straight to that.
        let attempts = match reattach_viewport_fallback(&viewport, live_panes) {
            Some(fallback) => {
                log::warn!(
                    "restoring remote tab {remote_tab_id} on {server_name} without its pane \
                     layout: it names a pane the tab no longer contains"
                );
                vec![fallback]
            }
            None if viewport_has_panes(&viewport) => vec![viewport.clone(), paneless],
            None => vec![viewport.clone()],
        };
        for attempt in attempts {
            if !self
                .reported_viewports
                .lock()
                .unwrap()
                .is_current(remote_tab_id, revision)
            {
                return Ok(None);
            }
            match self
                .client
                .set_client_viewport(codec::SetClientViewport {
                    tab_id: remote_tab_id,
                    viewport: attempt.clone(),
                })
                .await
            {
                Ok(state) => {
                    self.reported_viewports.lock().unwrap().restored(
                        remote_tab_id,
                        revision,
                        Some(attempt),
                    );
                    return Ok(Some(state));
                }
                Err(err) if crate::client::RemoteRpcError::is_cause_of(&err) => {
                    log::warn!(
                        "{server_name} refused the restored viewport of remote tab \
                         {remote_tab_id}: {err:#}"
                    );
                }
                Err(err) => {
                    return Err(err).with_context(|| {
                        format!("restoring viewport and access state for remote tab {remote_tab_id}")
                    });
                }
            }
        }
        log::warn!(
            "dropping the recorded viewport of remote tab {remote_tab_id} on {server_name}; \
             the frontend will report it again"
        );
        self.reported_viewports
            .lock()
            .unwrap()
            .restored(remote_tab_id, revision, None);
        Ok(None)
    }

    fn claim_lock(&self, tab_id: TabId) -> Arc<futures::lock::Mutex<()>> {
        self.frontend_claim_locks
            .lock()
            .unwrap()
            .entry(tab_id)
            .or_insert_with(|| Arc::new(futures::lock::Mutex::new(())))
            .clone()
    }

    /// Return false only for B's opaque non-owner state. In A, serialize an
    /// atomic claim before forwarding the terminal input.
    pub(crate) async fn prepare_remote_tab_input(
        &self,
        remote_tab_id: TabId,
    ) -> anyhow::Result<bool> {
        // The local session host's terminals are this machine's: the lease
        // decides who paints, not whether a layout may be restored into it.
        // Gating here refused the splits of a saved layout while the first
        // viewport was still being settled, and the thread stayed unbuilt.
        if self.client.is_local_session_host() {
            return Ok(true);
        }
        if self.remote_frontend_gate().obscures_terminal() {
            return Ok(false);
        }
        let Some(access) = self.remote_access_state() else {
            return Ok(false);
        };
        match access.mode {
            codec::FrontendAccessMode::Handoff => {
                return Ok(self.remote_owner_is_self(access.owner.as_ref()));
            }
            codec::FrontendAccessMode::TmuxLatest => {}
        }
        if self
            .remote_viewport_state(remote_tab_id)
            .is_some_and(|state| self.remote_owner_is_self(state.owner.as_ref()))
        {
            return Ok(true);
        }
        let lock = self.claim_lock(remote_tab_id);
        let _guard = lock.lock().await;
        if self
            .remote_viewport_state(remote_tab_id)
            .is_some_and(|state| self.remote_owner_is_self(state.owner.as_ref()))
        {
            return Ok(true);
        }
        let viewport = self
            .accepted_viewport(remote_tab_id)
            .ok_or_else(|| anyhow!("viewport for remote tab {remote_tab_id} is not ready"))?;
        let state = self
            .client
            .claim_client_viewport(codec::ClaimClientViewport {
                tab_id: remote_tab_id,
                viewport,
            })
            .await?;
        let owns = self.remote_owner_is_self(state.owner.as_ref());
        self.update_remote_access(state.access.clone());
        self.update_remote_viewport(state);
        Ok(owns)
    }

    pub(crate) fn remote_tab_input_is_blocked(&self) -> bool {
        self.remote_frontend_gate().obscures_terminal()
    }

    /// Connection readiness and Handoff ownership, independent of any tab's viewport.
    fn remote_frontend_refusal(&self) -> Option<String> {
        let gate = self.remote_frontend_gate();
        if gate.obscures_terminal() {
            return Some(match gate.overlay_message() {
                Some((title, _)) => title,
                None => "the terminal is not available here".to_string(),
            });
        }
        None
    }

    /// Why input for remote tab `remote_tab_id` would not reach the server
    /// from here now, or None if it may get there: what keeps a
    /// `ClientPane` from passing it on (its gate), and what
    /// `prepare_remote_tab_input` would find, without claiming anything.
    /// For input sent from where nothing shows why it went nowhere: a CLI,
    /// or a client of this process's own mux server.
    pub fn remote_tab_input_refusal(&self, remote_tab_id: TabId) -> Option<String> {
        if let Some(why) = self.remote_frontend_refusal() {
            return Some(why);
        }
        if self.client.is_local_session_host() {
            return None;
        }
        // As `prepare_remote_tab_input` decides, case for case.
        let Some(access) = self.remote_access_state() else {
            return Some("the server has not said yet who may type here".to_string());
        };
        match access.mode {
            codec::FrontendAccessMode::Handoff => {
                if self.remote_owner_is_self(access.owner.as_ref()) {
                    None
                } else {
                    Some("the terminal is being used on another device".to_string())
                }
            }
            codec::FrontendAccessMode::TmuxLatest => {
                let owned = self
                    .remote_viewport_state(remote_tab_id)
                    .is_some_and(|state| self.remote_owner_is_self(state.owner.as_ref()));
                let reported = self
                    .reported_viewports
                    .lock()
                    .unwrap()
                    .tabs
                    .get(&remote_tab_id)
                    .is_some_and(|history| history.accepted.is_some());
                (!owned && !reported).then(|| {
                    format!(
                        "no window here shows remote tab {remote_tab_id}, so it has no size \
                         to take input at"
                    )
                })
            }
        }
    }

    pub fn is_local(&self) -> bool {
        self.client.is_local
    }
}

#[derive(Clone, Debug)]
pub enum ClientDomainConfig {
    Unix(UnixDomain),
    Tls(TlsDomainClient),
    Ssh(SshDomain),
}

impl ClientDomainConfig {
    pub fn name(&self) -> &str {
        match self {
            ClientDomainConfig::Unix(unix) => &unix.name,
            ClientDomainConfig::Tls(tls) => &tls.name,
            ClientDomainConfig::Ssh(ssh) => &ssh.name,
        }
    }

    /// The session server of the machine the GUI runs on; see
    /// `UnixDomain::local_session_host`.
    pub fn is_local_session_host(&self) -> bool {
        matches!(self, ClientDomainConfig::Unix(unix) if unix.local_session_host)
    }

    pub fn local_echo_threshold_ms(&self) -> Option<u64> {
        match self {
            ClientDomainConfig::Unix(unix) => unix.local_echo_threshold_ms,
            ClientDomainConfig::Tls(tls) => tls.local_echo_threshold_ms,
            ClientDomainConfig::Ssh(ssh) => ssh.local_echo_threshold_ms,
        }
    }

    pub fn overlay_lag_indicator(&self) -> bool {
        match self {
            ClientDomainConfig::Unix(unix) => unix.overlay_lag_indicator,
            ClientDomainConfig::Tls(tls) => tls.overlay_lag_indicator,
            ClientDomainConfig::Ssh(ssh) => ssh.overlay_lag_indicator,
        }
    }

    pub fn label(&self) -> String {
        match self {
            ClientDomainConfig::Unix(unix) => format!("unix mux {}", unix.socket_path().display()),
            ClientDomainConfig::Tls(tls) => format!("TLS mux {}", tls.remote_address),
            ClientDomainConfig::Ssh(ssh) => {
                if let Some(user) = &ssh.username {
                    format!("SSH mux {}@{}", user, ssh.remote_address)
                } else {
                    format!("SSH mux {}", ssh.remote_address)
                }
            }
        }
    }

    pub fn connect_automatically(&self) -> bool {
        match self {
            ClientDomainConfig::Unix(unix) => unix.connect_automatically,
            ClientDomainConfig::Tls(tls) => tls.connect_automatically,
            ClientDomainConfig::Ssh(ssh) => ssh.connect_automatically,
        }
    }
}

impl ClientInner {
    pub fn new(
        local_domain_id: DomainId,
        client: Client,
        local_echo_threshold_ms: Option<u64>,
        overlay_lag_indicator: bool,
    ) -> Self {
        let ready_server_id = client.remote_server_id();
        Self {
            client,
            local_domain_id,
            local_echo_threshold_ms,
            overlay_lag_indicator,
            remote_to_local_window: Mutex::new(HashMap::new()),
            remote_to_local_tab: Mutex::new(HashMap::new()),
            remote_to_local_pane: Mutex::new(HashMap::new()),
            waiting_pushes: WaitingPushes::default(),
            remote_agent_statuses: Mutex::new(RemoteMirror::default()),
            remote_foreground_programs: Mutex::new(RemoteMirror::default()),
            pending_kills: Mutex::new(HashSet::new()),
            remote_viewports: Mutex::new(HashMap::new()),
            remote_access: Mutex::new(None),
            reported_viewports: Mutex::new(ReportedViewports::default()),
            frontend_recovery_intents: Mutex::new(HashMap::new()),
            frontend_claim_locks: Mutex::new(HashMap::new()),
            remote_to_local_stack: Mutex::default(),
            focused_remote_pane_id: Mutex::new(None),
            focus_advised_at: Mutex::new(None),
            mutations_in_flight: std::sync::atomic::AtomicUsize::new(0),
            resync_deferred: std::sync::atomic::AtomicBool::new(false),
            frontend_recovery_barrier: Mutex::new(None),
            ready_server_id: Mutex::new(ready_server_id),
            pending_recovery_targets: Mutex::new(HashMap::new()),
            pending_recovery_windows: Mutex::new(HashMap::new()),
            viewport_latency: Mutex::new(ViewportLatencyState::default()),
        }
    }
}

impl ClientInner {
    pub(crate) fn note_pending_kill(&self, remote_pane_id: PaneId) {
        self.pending_kills.lock().unwrap().insert(remote_pane_id);
    }

    pub(crate) fn forget_pending_kill(&self, remote_pane_id: PaneId) {
        self.pending_kills.lock().unwrap().remove(&remote_pane_id);
    }

    /// Whether every pane of this tab is one we asked the server to kill.
    fn tab_is_being_killed(&self, tabroot: &mux::tab::PaneNode) -> bool {
        let mut pane_ids = Vec::new();
        collect_pane_ids(tabroot, &mut pane_ids);
        if pane_ids.is_empty() {
            return false;
        }
        let pending = self.pending_kills.lock().unwrap();
        pane_ids.iter().all(|pane_id| pending.contains(pane_id))
    }
}

fn collect_pane_ids(node: &mux::tab::PaneNode, out: &mut Vec<PaneId>) {
    match node {
        mux::tab::PaneNode::Empty => {}
        mux::tab::PaneNode::Split { left, right, .. } => {
            collect_pane_ids(left, out);
            collect_pane_ids(right, out);
        }
        mux::tab::PaneNode::Leaf(entry) => out.push(entry.pane_id),
        mux::tab::PaneNode::Stack(stack) => {
            out.extend(stack.panes.iter().map(|entry| entry.pane_id))
        }
    }
}

/// Keep a mirrored window's tabs in the order the server lists them: move
/// `tab_id` to `*slot`, the next listed position, and move that on. A tab the
/// window does not hold takes no position.
fn place_in_listed_order(window: &mut Window, slot: &mut usize, tab_id: TabId) {
    let Some(at) = window.idx_by_id(tab_id) else {
        return;
    };
    if at != *slot && *slot < window.len() {
        let active = window.get_active().map(|tab| tab.tab_id());
        let moved = window.remove_by_idx(at);
        window.insert(*slot, &moved);
        if let Some(active) = active.and_then(|id| window.idx_by_id(id)) {
            window.set_active_without_saving(active);
        }
    }
    *slot += 1;
}

/// `place_in_listed_order` for `window_id`, with the positions `placed` has
/// handed out in it so far.
fn place_listed_tab(
    mux: &Mux,
    placed: &mut HashMap<WindowId, usize>,
    window_id: WindowId,
    tab_id: TabId,
) {
    if let Some(mut window) = mux.get_window_mut(window_id) {
        place_in_listed_order(&mut window, placed.entry(window_id).or_insert(0), tab_id);
    }
}

#[derive(Default)]
struct StackIds {
    by_remote: HashMap<usize, usize>,
    locals: HashSet<usize>,
}

impl StackIds {
    fn clear(&mut self) {
        *self = Self::default();
    }

    fn retain_live(&mut self, live: &HashSet<usize>) {
        self.by_remote.retain(|_, local| live.contains(local));
        self.locals.retain(|local| live.contains(local));
    }
}

/// Bind a newly named stack to its existing leaf once. Never give a
/// second remote stack the same local id, even when a pane moved.
fn local_stack_id(
    ids: &Mutex<StackIds>,
    remote: usize,
    previous: impl FnOnce() -> Option<usize>,
) -> usize {
    if let Some(id) = ids.lock().unwrap().by_remote.get(&remote) {
        return *id;
    }
    // Looking up the previous pane takes mux and tab locks.
    let previous = previous();
    let mut ids = ids.lock().unwrap();
    let StackIds { by_remote, locals } = &mut *ids;
    *by_remote.entry(remote).or_insert_with(|| {
        let id = previous
            .filter(|id| !locals.contains(id))
            .unwrap_or_else(mux::tab::alloc_pane_stack_id);
        locals.insert(id);
        id
    })
}

/// The panes the server lists under each remote tab. A tab whose tree is
/// empty has no entry.
fn remote_tab_panes(tabs: &[mux::tab::PaneNode]) -> HashMap<TabId, HashSet<PaneId>> {
    fn walk(node: &mux::tab::PaneNode, out: &mut HashMap<TabId, HashSet<PaneId>>) {
        match node {
            mux::tab::PaneNode::Empty => {}
            mux::tab::PaneNode::Split { left, right, .. } => {
                walk(left, out);
                walk(right, out);
            }
            mux::tab::PaneNode::Leaf(entry) => {
                out.entry(entry.tab_id).or_default().insert(entry.pane_id);
            }
            mux::tab::PaneNode::Stack(stack) => {
                for entry in &stack.panes {
                    out.entry(entry.tab_id).or_default().insert(entry.pane_id);
                }
            }
        }
    }
    let mut out = HashMap::new();
    for node in tabs {
        walk(node, &mut out);
    }
    out
}

/// A viewport recorded before an outage, checked against the panes the
/// server still holds in its tab. `None` when it can be replayed as it
/// is. One that names a pane the tab no longer contains would be refused
/// outright, so it comes back with its panes removed: the tab keeps its
/// size and the server's own split tree, and the frontend describes the
/// layout again from what it really shows.
fn reattach_viewport_fallback(
    viewport: &codec::ClientViewport,
    tab_panes: &HashSet<PaneId>,
) -> Option<codec::ClientViewport> {
    match viewport {
        codec::ClientViewport::CellGrid { .. } => None,
        codec::ClientViewport::Native { size, panes } => {
            if panes.iter().all(|pane| tab_panes.contains(&pane.pane_id)) {
                None
            } else {
                Some(codec::ClientViewport::Native {
                    size: *size,
                    panes: Vec::new(),
                })
            }
        }
    }
}

/// Whether a viewport carries pane geometry that a refusal could be about.
fn viewport_has_panes(viewport: &codec::ClientViewport) -> bool {
    matches!(viewport, codec::ClientViewport::Native { panes, .. } if !panes.is_empty())
}

impl ClientInner {
    fn begin_structure_mutation(self: &Arc<Self>) -> StructureMutationGuard {
        self.mutations_in_flight
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        StructureMutationGuard {
            inner: Arc::downgrade(self),
        }
    }

    fn structure_mutation_in_flight(&self) -> bool {
        self.release_stale_frontend_recovery_barrier();
        self.mutations_in_flight
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0
    }

    fn defer_resync(&self) {
        self.resync_deferred
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn begin_frontend_recovery(
        &self,
        generation: u64,
        targets: impl IntoIterator<Item = (FrontendRecoverySlot, TabId)>,
        structure: Option<StructureMutationGuard>,
    ) {
        let pending = targets.into_iter().collect::<HashMap<_, _>>();
        if generation != self.client.connection_generation() {
            // A newer attempt already owns the slot; a barrier for this
            // one would never be acknowledged and would hold resyncs back
            // for good.
            log::info!(
                "not arming the frontend recovery barrier for mux generation {generation}: \
                 the connection is at generation {}",
                self.client.connection_generation()
            );
            return;
        }
        *self.frontend_recovery_barrier.lock().unwrap() =
            Some(FrontendRecoveryBarrier::new(generation, pending, structure));
    }

    /// Drop a recovery barrier the frontend is never going to acknowledge:
    /// one from a superseded generation, or one older than
    /// `FRONTEND_RECOVERY_DEADLINE` (a tab the user switched away from never
    /// publishes its geometry). Its hold on push-driven resyncs goes with it.
    fn release_stale_frontend_recovery_barrier(&self) {
        let stale = {
            let mut barrier = self.frontend_recovery_barrier.lock().unwrap();
            let Some(armed) = barrier.as_ref() else {
                return;
            };
            let superseded = armed.generation != self.client.connection_generation();
            let overdue = armed.started_at.elapsed() > FRONTEND_RECOVERY_DEADLINE;
            if !superseded && !overdue {
                return;
            }
            barrier.take().map(|b| (b.generation, superseded, b.started_at.elapsed()))
        };
        if let Some((generation, superseded, waited)) = stale {
            log::warn!(
                "releasing the frontend recovery barrier for mux generation {generation} after {waited:?}: {}",
                if superseded { "superseded" } else { "never acknowledged" }
            );
            // An overdue barrier of the live generation was the last thing
            // between this connection and Ready: the reattach returned early
            // to wait for it, and nothing else marks the session usable.
            // Left as it was, the panes sat behind "Restoring terminal
            // state…" for as long as the connection lived, and the
            // reconnect loop later read that as an outage still running.
            if !superseded {
                self.mark_server_recovered();
                self.client.mark_ready();
                wake_thinkterm_frontend();
            }
        }
    }

    fn ready_server_id(&self) -> Option<String> {
        self.ready_server_id.lock().unwrap().clone()
    }

    fn mark_server_recovered(&self) {
        *self.ready_server_id.lock().unwrap() = self.client.remote_server_id();
        self.pending_recovery_targets.lock().unwrap().clear();
        self.pending_recovery_windows.lock().unwrap().clear();
    }

    fn recovery_targets(&self) -> Vec<ReconnectRecoveryTarget> {
        let pending = self.pending_recovery_targets.lock().unwrap();
        if pending.is_empty() {
            drop(pending);
            self.reconnect_recovery_targets()
        } else {
            let mut targets = pending.values().cloned().collect::<Vec<_>>();
            targets.sort_by_key(|target| target.slot);
            targets
        }
    }

    fn remember_recovery_targets(&self, targets: &[ReconnectRecoveryTarget]) {
        let mut pending = self.pending_recovery_targets.lock().unwrap();
        if pending.is_empty() {
            pending.extend(targets.iter().cloned().map(|target| (target.slot, target)));
        }
    }

    fn pending_frontend_recovery(
        &self,
        slot: FrontendRecoverySlot,
        local_tab_id: TabId,
    ) -> Option<u64> {
        let barrier = self.frontend_recovery_barrier.lock().unwrap();
        let barrier = barrier.as_ref()?;
        (barrier.generation == self.client.connection_generation()
            && barrier.pending.get(&slot) == Some(&local_tab_id))
        .then_some(barrier.generation)
    }

    fn acknowledge_frontend_recovery(
        &self,
        slot: FrontendRecoverySlot,
        local_tab_id: TabId,
        generation: u64,
    ) -> bool {
        let (ack, waited) = {
            let mut barrier = self.frontend_recovery_barrier.lock().unwrap();
            let started_at = barrier.as_ref().map(|barrier| barrier.started_at);
            let ack = acknowledge_recovery_target(
                &mut barrier,
                slot,
                local_tab_id,
                generation,
                self.client.connection_generation(),
            );
            (ack, started_at.map(|started_at| started_at.elapsed()))
        };
        if ack == FrontendRecoveryAck::Complete {
            self.mark_server_recovered();
            self.client.mark_ready();
            log::info!(
                "frontend geometry restored for mux generation {generation} after {:?}",
                waited.unwrap_or_default()
            );
            wake_thinkterm_frontend();
        }
        ack != FrontendRecoveryAck::Ignored
    }

    fn fail_frontend_recovery(
        &self,
        slot: FrontendRecoverySlot,
        local_tab_id: TabId,
        generation: u64,
        reason: String,
    ) -> bool {
        if self.pending_frontend_recovery(slot, local_tab_id) != Some(generation) {
            return false;
        }
        self.client.abort_connection_generation(generation, reason);
        true
    }
}

/// Lease state the server pushed before this domain had an inner to keep
/// it in. A server tells a registering client where the frontend lease
/// stands right after the handshake, which is before the attach has built
/// the inner; thrown away, that state never came again for a tab nobody
/// touched, and the frontend sat behind "Restoring terminal state".
#[derive(Default)]
struct EarlyRemoteState {
    generation: u64,
    access: Option<codec::FrontendAccessState>,
    viewports: Vec<codec::ClientViewportState>,
}

/// Numbers for the labels given to mirrors here. Telling the server one
/// that fails keeps it for the next sync only while it is the latest:
/// told after a later one, it would undo that. The mirror cannot say which
/// is the latest, as the server telling back an earlier one may have
/// landed over it.
#[derive(Default)]
struct LabelEdits {
    last: u64,
    /// Each mirror's latest number, until the server takes that label.
    latest: HashMap<PaneId, u64>,
}

impl LabelEdits {
    /// Number the label just given to `pane_id`: the latest now.
    fn number(&mut self, pane_id: PaneId) -> u64 {
        self.last += 1;
        self.latest.insert(pane_id, self.last);
        self.last
    }

    /// Whether the label numbered `number`, after telling the server it,
    /// is to be kept for the next sync: one not `taken`, while still the
    /// latest. One taken lets its number go.
    fn settle(&mut self, pane_id: PaneId, number: u64, taken: bool) -> bool {
        if self.latest.get(&pane_id) != Some(&number) {
            return false;
        }
        if taken {
            self.latest.remove(&pane_id);
        }
        !taken
    }

    fn forget(&mut self, pane_id: PaneId) {
        self.latest.remove(&pane_id);
    }
}

pub struct ClientDomain {
    config: ClientDomainConfig,
    label: String,
    inner: Mutex<Option<Arc<ClientInner>>>,
    early_remote_state: Mutex<EarlyRemoteState>,
    /// True while an attach is in flight (state() stays Detached until
    /// finish_attach installs the inner, so state alone can't dedupe).
    attaching: std::sync::atomic::AtomicBool,
    /// Count of attach retry loops currently running, backoff gaps included.
    /// `attaching` covers only a single attempt; the UI needs to know the
    /// engine has not given up between attempts, or every backoff gap paints
    /// as a disconnect.
    attach_retries: std::sync::atomic::AtomicUsize,
    /// Attempt x of y of the running attach retry sequence, for the progress
    /// tab title and the sidebar's orange "Connecting…" row.
    attach_progress: AttachProgress,
    /// Serializes topology snapshots. Immediate callers join an active
    /// generation; background pushes coalesce behind one trailing pass.
    resync_coordinator: Mutex<ResyncCoordinatorState>,
    /// Labels given to mirrors here that the server has not heard of: given
    /// while detached, or telling it failed. Told on the next sync; one per
    /// mirror at most, dropped with it.
    unsent_labels: Mutex<HashMap<PaneId, Option<String>>>,
    label_edits: Mutex<LabelEdits>,
    local_domain_id: DomainId,
    /// The next attach and secondary connections use the credentials captured
    /// with this configuration. The active client keeps its own binding.
    ssh: Mutex<Option<SshConnectionConfig>>,
}

async fn update_remote_workspace(
    local_domain_id: DomainId,
    pdu: codec::SetWindowWorkspace,
) -> anyhow::Result<()> {
    let inner = ClientDomain::get_client_inner_for_domain(local_domain_id)?;
    inner.client.set_window_workspace(pdu).await?;
    Ok(())
}

/// After telling the server the label numbered `number` for the mirror
/// `pane_id`: one it did not take is kept for the next sync while it is
/// the latest, and shown on the mirror again, where the server telling
/// back an earlier one may have landed over it.
fn settle_label(
    local_domain_id: DomainId,
    pane_id: PaneId,
    label: Option<String>,
    number: u64,
    taken: bool,
) {
    let Some(mux) = Mux::try_get() else {
        return;
    };
    let Some(domain) = mux.get_domain(local_domain_id) else {
        return;
    };
    let Some(domain) = domain.downcast_ref::<ClientDomain>() else {
        return;
    };
    if !domain
        .label_edits
        .lock()
        .unwrap()
        .settle(pane_id, number, taken)
    {
        return;
    }
    domain
        .unsent_labels
        .lock()
        .unwrap()
        .insert(pane_id, label.clone());
    mux.set_pane_label_from_server(pane_id, label.as_deref());
}

/// Tell the server the label numbered `number` given to its pane
/// `remote_pane_id`, mirrored here as `pane_id`.
fn send_label(
    inner: Arc<ClientInner>,
    pane_id: PaneId,
    remote_pane_id: PaneId,
    label: Option<String>,
    number: u64,
) {
    promise::spawn::spawn(async move {
        let sent = inner
            .client
            .set_pane_label(codec::PaneLabelChanged {
                pane_id: remote_pane_id,
                label: label.clone(),
            })
            .await;
        if let Err(err) = &sent {
            log::debug!("pane {pane_id}: the server did not take its label: {err:#}");
        }
        settle_label(inner.local_domain_id, pane_id, label, number, sent.is_ok());
    })
    .detach();
}

fn mux_notify_client_domain(local_domain_id: DomainId, notif: MuxNotification) -> bool {
    let mux = Mux::get();
    let domain = match mux.get_domain(local_domain_id) {
        Some(domain) => domain,
        None => return false,
    };
    let client_domain = match domain.downcast_ref::<ClientDomain>() {
        Some(c) => c,
        None => return false,
    };

    match notif {
        MuxNotification::ActiveWorkspaceChanged(_client_id) => {
            // TODO: advice remote host of interesting workspaces
        }
        MuxNotification::WorkspaceRenamed {
            old_workspace,
            new_workspace,
        } => {
            if let Some(inner) = client_domain.inner() {
                let workspaces = Mux::get().iter_workspaces();
                if workspaces.contains(&old_workspace) {
                    promise::spawn::spawn(async move {
                        inner
                            .client
                            .rename_workspace(codec::RenameWorkspace {
                                old_workspace,
                                new_workspace,
                            })
                            .await
                    })
                    .detach();
                }
            }
        }
        MuxNotification::WindowWorkspaceChanged(window_id) => {
            // Mux::get_window() may trigger a borrow error if called
            // immediately; defer the bulk of this work.
            // <https://github.com/wezterm/wezterm/issues/2638>
            promise::spawn::spawn_into_main_thread(async move {
                let mux = Mux::get();
                let domain = match mux.get_domain(local_domain_id) {
                    Some(domain) => domain,
                    None => return,
                };
                let domain = match domain.downcast_ref::<ClientDomain>() {
                    Some(domain) => domain,
                    None => return,
                };
                if let Some(remote_window_id) = domain.local_to_remote_window_id(window_id) {
                    if let Some(workspace) = mux
                        .get_window(window_id)
                        .map(|w| w.get_workspace().to_string())
                    {
                        promise::spawn::spawn_into_main_thread(async move {
                            let request = codec::SetWindowWorkspace {
                                window_id: remote_window_id,
                                workspace,
                            };
                            let _ = update_remote_workspace(local_domain_id, request).await;
                        })
                        .detach();
                    }
                } else {
                    log::debug!(
                        "local window id {window_id} has no known remote window \
                        id while reconciling a local WindowWorkspaceChanged event"
                    );
                }
            })
            .detach();
        }
        // The server is where a label lives: one it told is not told back,
        // where an old one could undo a rename on its way there.
        MuxNotification::PaneLabelChanged {
            pane_id,
            label,
            from_server: false,
        } => {
            let Some(pane) = mux
                .get_pane(pane_id)
                .filter(|pane| pane.domain_id() == local_domain_id)
            else {
                return true;
            };
            let Some(mirror) = pane.downcast_ref::<ClientPane>() else {
                return true;
            };
            let number = client_domain.label_edits.lock().unwrap().number(pane_id);
            let Some(inner) = client_domain.inner() else {
                client_domain
                    .unsent_labels
                    .lock()
                    .unwrap()
                    .insert(pane_id, label);
                return true;
            };
            // This label is the one to tell: one kept from before would
            // follow it on the next sync and undo it.
            client_domain.unsent_labels.lock().unwrap().remove(&pane_id);
            // Not for a mirror left from a server runtime since replaced:
            // its remote id could name another pane now.
            if mirror.belongs_to_remote_server(inner.client.remote_server_id().as_deref()) {
                send_label(inner, pane_id, mirror.remote_pane_id(), label, number);
            }
        }
        MuxNotification::PaneRemoved(pane_id) => {
            client_domain.unsent_labels.lock().unwrap().remove(&pane_id);
            client_domain.label_edits.lock().unwrap().forget(pane_id);
        }
        MuxNotification::TabTitleChanged { tab_id, title } => {
            if let Some(remote_tab_id) = client_domain.local_to_remote_tab_id(tab_id) {
                if let Some(inner) = client_domain.inner() {
                    promise::spawn::spawn(async move {
                        inner
                            .client
                            .set_tab_title(codec::TabTitleChanged {
                                tab_id: remote_tab_id,
                                title,
                            })
                            .await
                    })
                    .detach();
                }
            }
        }
        MuxNotification::WindowTitleChanged {
            window_id,
            title: _,
        } => {
            if let Some(remote_window_id) = client_domain.local_to_remote_window_id(window_id) {
                if let Some(inner) = client_domain.inner() {
                    promise::spawn::spawn_into_main_thread(async move {
                        // De-bounce the title propagation.
                        // There is a bit of a race condition with these async
                        // updates that can trigger a cycle of WindowTitleChanged
                        // PDUs being exchanged between client and server if the
                        // title is changed twice in quick succession.
                        // To avoid that, here on the client, we wait a second
                        // and then report the now-current name of the window, rather
                        // than propagating the title encoded in the MuxNotification.
                        smol::Timer::after(std::time::Duration::from_secs(1)).await;
                        if let Some(mux) = Mux::try_get() {
                            let title = mux
                                .get_window(window_id)
                                .map(|win| win.get_title().to_string());
                            if let Some(title) = title {
                                inner
                                    .client
                                    .set_window_title(codec::WindowTitleChanged {
                                        window_id: remote_window_id,
                                        title,
                                    })
                                    .await?;
                            }
                        }
                        anyhow::Result::<()>::Ok(())
                    })
                    .detach();
                }
            }
        }
        _ => {}
    }
    true
}

/// Receives a mux server's ThinkTerm sidebar tree whenever it arrives, either
/// as the answer to a fetch or as a server push.
///
/// `wezterm-client` has no way to reach into the GUI's store, and the GUI is
/// the only thing that knows how to merge a shared tree with this device's own
/// state, so it registers a sink here at startup. Headless clients (the CLI,
/// the mux server's own client domains) simply never register one and the
/// trees are dropped.
pub type ThinkTermTreeSink = fn(domain_name: &str, tree: codec::ThinkTermTree);

/// Receives the authoritative tree-plus-live-topology view exported by one
/// mux server. Thin frontends keep it separate per client-domain name.
pub type ThinkTermSessionSink =
    fn(domain_name: &str, connection_generation: u64, state: codec::ThinkTermSessionState);

/// Announces a fresh connection to a server, before anything is asked of it.
///
/// Trees do not carry which connection they belong to, and the client has to
/// know: everything it believes about a server's tree describes the previous
/// connection, and a server that comes back having lost or rolled back its own
/// copy must be able to say so rather than be dismissed as out of date.
pub type ThinkTermConnectSink = fn(domain_name: &str, connection_generation: u64);

/// Wakes a blocking thin frontend as soon as the transport reader receives
/// anything.  The actual PDU is still processed on the main-thread executor;
/// this hook only breaks the frontend out of `poll_input(None)` so that the
/// executor can run without a fixed polling timer.
pub type ThinkTermFrontendWakeSink = fn();

/// Requests one geometry publication after a replacement mux topology has
/// been installed and its recovery barrier is armed.  TabAddedToWindow is
/// emitted while the replacement is still being assembled, so a GUI can
/// otherwise publish too early and leave the barrier waiting forever when no
/// later resize or tab switch happens.
pub type ThinkTermFrontendRecoverySink = fn(
    domain_id: DomainId,
    connection_generation: u64,
    recovery_targets: Vec<ThinkTermFrontendRecoveryTarget>,
);

lazy_static::lazy_static! {
    static ref THINKTERM_TREE_SINK: Mutex<Option<ThinkTermTreeSink>> = Mutex::new(None);
    static ref THINKTERM_CONNECT_SINK: Mutex<Option<ThinkTermConnectSink>> = Mutex::new(None);
    static ref THINKTERM_SESSION_SINK: Mutex<Option<ThinkTermSessionSink>> = Mutex::new(None);
    static ref THINKTERM_FRONTEND_WAKE_SINK: Mutex<Option<ThinkTermFrontendWakeSink>> = Mutex::new(None);
    static ref THINKTERM_FRONTEND_RECOVERY_SINK: Mutex<Option<ThinkTermFrontendRecoverySink>> = Mutex::new(None);
}

pub fn set_thinkterm_tree_sink(sink: ThinkTermTreeSink) {
    THINKTERM_TREE_SINK.lock().unwrap().replace(sink);
}

pub fn set_thinkterm_connect_sink(sink: ThinkTermConnectSink) {
    THINKTERM_CONNECT_SINK.lock().unwrap().replace(sink);
}

pub fn set_thinkterm_session_sink(sink: ThinkTermSessionSink) {
    THINKTERM_SESSION_SINK.lock().unwrap().replace(sink);
}

pub fn set_thinkterm_frontend_wake_sink(sink: ThinkTermFrontendWakeSink) {
    THINKTERM_FRONTEND_WAKE_SINK.lock().unwrap().replace(sink);
}

pub fn set_thinkterm_frontend_recovery_sink(sink: ThinkTermFrontendRecoverySink) {
    THINKTERM_FRONTEND_RECOVERY_SINK
        .lock()
        .unwrap()
        .replace(sink);
}

pub(crate) fn wake_thinkterm_frontend() {
    let sink = *THINKTERM_FRONTEND_WAKE_SINK.lock().unwrap();
    if let Some(sink) = sink {
        sink();
    }
}

fn request_thinkterm_frontend_recovery(
    domain_id: DomainId,
    connection_generation: u64,
    recovery_targets: Vec<ThinkTermFrontendRecoveryTarget>,
) {
    let sink = *THINKTERM_FRONTEND_RECOVERY_SINK.lock().unwrap();
    if let Some(sink) = sink {
        sink(domain_id, connection_generation, recovery_targets);
    }
}

pub(crate) fn deliver_thinkterm_tree(config: &ClientDomainConfig, tree: codec::ThinkTermTree) {
    // The local session host's tree mirrors the local Spaces; the sink
    // merges it like any other server's.
    let sink = *THINKTERM_TREE_SINK.lock().unwrap();
    if let Some(sink) = sink {
        sink(config.name(), tree);
    }
}

/// Told when the local session host came back as a different, empty
/// server: every mirror of this domain shows a terminal that no longer
/// exists. The GUI rebuilds each affected window's thread from its layout
/// store; without a sink the mirrors are simply dropped.
pub type LocalSessionHostReplacedSink = fn(DomainId);

lazy_static::lazy_static! {
    static ref LOCAL_SESSION_HOST_REPLACED_SINK: Mutex<Option<LocalSessionHostReplacedSink>> =
        Mutex::new(None);
}

pub fn set_local_session_host_replaced_sink(sink: LocalSessionHostReplacedSink) {
    LOCAL_SESSION_HOST_REPLACED_SINK.lock().unwrap().replace(sink);
}

pub(crate) fn deliver_thinkterm_connected(domain_name: &str, connection_generation: u64) {
    let sink = *THINKTERM_CONNECT_SINK.lock().unwrap();
    if let Some(sink) = sink {
        sink(domain_name, connection_generation);
    }
}

pub(crate) fn deliver_thinkterm_session(
    domain_name: &str,
    connection_generation: u64,
    state: codec::ThinkTermSessionState,
) {
    let sink = *THINKTERM_SESSION_SINK.lock().unwrap();
    if let Some(sink) = sink {
        sink(domain_name, connection_generation, state);
    }
}

impl ClientDomain {
    /// Whether this domain is the session server of the machine the GUI
    /// runs on: its panes are local terminals kept out of process, not a
    /// remote host, and the GUI treats them as local everywhere it would
    /// otherwise treat a client domain as remote.
    pub fn is_local_session_host(&self) -> bool {
        self.config.is_local_session_host()
    }

    pub fn client_domain_config(&self) -> &ClientDomainConfig {
        &self.config
    }

    /// The command to ask the server for. The session server of this
    /// machine builds its commands in its own process, where the shell the
    /// user chose in the GUI is not known: a spawn that asks for the
    /// default program names that shell explicitly.
    fn command_spec_for(&self, command: Option<&CommandBuilder>) -> Option<CommandSpec> {
        // A local script can reach a remote pane through the GUI. Check
        // the actual destination on every hop, including proxy commands.
        if self.unix_socket_path().is_none() {
            return command.map(CommandSpec::with_host_env);
        }
        let wants_default_prog = command.map_or(true, CommandBuilder::is_default_prog);
        let chosen = if self.is_local_session_host() && wants_default_prog {
            mux::default_prog::preferred_argv()
        } else {
            None
        };
        let Some(argv) = chosen else {
            return command.map(CommandSpec::from_command_builder);
        };
        // Applied the way the in-process domain applies it: a bare shell
        // travels as `SHELL`, so the server still runs it as the login
        // shell; a shell with arguments is taken literally.
        let mut cmd = command
            .cloned()
            .unwrap_or_else(CommandBuilder::new_default_prog);
        match mux::default_prog::shell_application(&argv, cfg!(windows)) {
            Some(mux::default_prog::ShellApplication::ShellEnv(shell)) => {
                // The builder's base environment already carries the login
                // SHELL; the choice replaces it.
                cmd.env("SHELL", shell);
            }
            Some(mux::default_prog::ShellApplication::Argv(argv)) => {
                *cmd.get_argv_mut() = argv.into_iter().map(Into::into).collect();
            }
            None => {}
        }
        // A restored pane's command made only to carry the name of what it
        // showed, or of the program it resumes, carries the choice now too,
        // which the server must keep.
        mux::kept_output::filled_in(&mut cmd);
        mux::program_resume::filled_in(&mut cmd);
        Some(CommandSpec::from_command_builder(&cmd))
    }

    /// The unix socket this domain connects to, if it is a unix domain
    /// that connects to a socket at all. A mux server uses it to tell a
    /// client domain that leads back to its own socket from one that leads
    /// elsewhere. A domain that goes through a proxy command leads
    /// wherever the proxy does; its configured socket path is not used and
    /// defaults to the very path a server listens on.
    pub fn unix_socket_path(&self) -> Option<std::path::PathBuf> {
        match &self.config {
            ClientDomainConfig::Unix(unix) if unix.proxy_command.is_none() => {
                Some(unix.socket_path())
            }
            _ => None,
        }
    }

    /// Whether a PDU from connection `generation` is for this domain as it
    /// stands. During the first attach, a push from a failed QUIC attempt
    /// can still be queued when its SSH replacement starts registering.
    /// Only keep the newest generation's early lease reports.
    pub fn accepts_connection_generation(&self, generation: u64) -> bool {
        match self.connection_generation() {
            Some(current) => current == generation,
            None => {
                let mut early = self.early_remote_state.lock().unwrap();
                if generation > early.generation {
                    *early = EarlyRemoteState {
                        generation,
                        ..Default::default()
                    };
                }
                generation == early.generation
            }
        }
    }

    pub fn new(config: ClientDomainConfig) -> Self {
        let ssh = match &config {
            ClientDomainConfig::Ssh(domain) => Some(SshConnectionConfig::new(domain.clone())),
            _ => None,
        };
        Self::with_config(config, ssh)
    }

    pub fn with_ssh_connection(ssh: SshConnectionConfig) -> Self {
        Self::with_config(ClientDomainConfig::Ssh(ssh.domain.clone()), Some(ssh))
    }

    fn with_config(config: ClientDomainConfig, ssh: Option<SshConnectionConfig>) -> Self {
        let local_domain_id = alloc_domain_id();
        let label = config.label();
        Mux::get().subscribe(move |notif| mux_notify_client_domain(local_domain_id, notif));
        Self {
            config,
            label,
            inner: Mutex::new(None),
            early_remote_state: Mutex::new(EarlyRemoteState::default()),
            attaching: std::sync::atomic::AtomicBool::new(false),
            attach_retries: std::sync::atomic::AtomicUsize::new(0),
            attach_progress: AttachProgress::default(),
            resync_coordinator: Mutex::new(ResyncCoordinatorState::default()),
            unsent_labels: Mutex::new(HashMap::new()),
            label_edits: Mutex::new(LabelEdits::default()),
            local_domain_id,
            ssh: Mutex::new(ssh),
        }
    }

    /// The distro id the remote mux reported at handshake. `None` until the
    /// domain is attached, or when the server is not on a machine with an
    /// `/etc/os-release`.
    pub fn remote_os_release(&self) -> Option<String> {
        self.inner()?.client.remote_os_release()
    }

    pub fn connect_client(&self) -> Option<crate::client::Client> {
        let inner = self.inner()?;
        (inner.client.connection_phase() == ClientConnectionPhase::Ready)
            .then(|| inner.client.clone())
    }

    pub(crate) fn inner(&self) -> Option<Arc<ClientInner>> {
        self.inner.lock().unwrap().as_ref().map(Arc::clone)
    }

    pub fn connect_automatically(&self) -> bool {
        self.config.connect_automatically()
    }

    /// Return the SSH transport configuration for callers that need to open a
    /// separate, non-mux SSH channel (for example, ThinkTerm's opt-in SFTP
    /// file browser).  Unix and TLS client domains intentionally return None.
    ///
    /// The clone keeps `ClientDomain`'s live transport private: consumers
    /// cannot accidentally share the mux Session and stall terminal traffic.
    pub fn ssh_domain_config(&self) -> Option<SshDomain> {
        self.ssh
            .lock()
            .unwrap()
            .as_ref()
            .map(|ssh| ssh.domain.clone())
    }

    pub fn ssh_connection_config(&self) -> Option<SshConnectionConfig> {
        self.ssh.lock().unwrap().clone()
    }

    /// Keep a route edit for the next attach. The client already attached
    /// continues using the configuration and binding it received.
    pub fn set_ssh_config_for_next_attach(&self, domain: SshDomain) {
        let mut guard = self.ssh.lock().unwrap();
        if let Some(ssh) = guard.as_mut() {
            let passwords = StoredPasswords::of(&domain);
            ssh.update(domain, passwords);
        }
    }

    /// The saved host already captured its credentials before handing them to us.
    pub fn set_ssh_connection_for_next_attach(&self, connection: SshConnectionConfig) {
        let mut guard = self.ssh.lock().unwrap();
        if let Some(inner) = self.inner() {
            inner
                .client
                .set_stored_passwords(connection.passwords.clone());
            inner.client.set_quic(connection.domain.quic);
        }
        *guard = Some(connection);
    }

    pub fn set_stored_passwords(&self, passwords: StoredPasswords) {
        let mut guard = self.ssh.lock().unwrap();
        let Some(ssh) = guard.as_mut() else { return };
        if !ssh.passwords.same_way(&passwords)
            && !StoredPasswords::of(&ssh.domain).same_way(&passwords)
        {
            return;
        }
        let mut domain = ssh.domain.clone();
        domain.stored_password = passwords.host.clone();
        for (jump, kept) in domain.jump_hosts.iter_mut().zip(&passwords.jumps) {
            jump.stored_password = kept.password.clone();
        }
        ssh.update(domain, passwords);
        if let Some(inner) = self.inner() {
            inner.client.set_stored_passwords(ssh.passwords.clone());
        }
    }

    /// The transport died and the background reconnect loop is trying to
    /// get back; authoritative connection-health signal for indicators
    /// (pane tardiness only trips after something is sent on the pane).
    pub fn is_reconnecting(&self) -> bool {
        self.inner()
            .map_or(false, |inner| inner.client.is_reconnecting())
    }

    pub fn automatic_remote_pane_resize(&self, pane_is_tardy: bool) -> AutomaticRemotePaneResize {
        let Some(inner) = self.inner() else {
            return AutomaticRemotePaneResize::OnRelease;
        };
        let choice = inner.viewport_latency.lock().unwrap().choose(
            Instant::now(),
            inner.client.connection_phase() == ClientConnectionPhase::Ready,
            pane_is_tardy,
        );
        choice
    }

    /// Automatic reconnection failed for long enough that the retry loop
    /// parked itself; nothing is torn down, and resume_reconnect() starts
    /// another round.
    pub fn is_reconnect_suspended(&self) -> bool {
        self.inner()
            .map_or(false, |inner| inner.client.reconnect_is_suspended())
    }

    /// The connection had its server and has lost it: the transport is
    /// gone, and the reconnect loop is waiting to try again or has parked
    /// itself. Not while registering or syncing, on the way back or on a
    /// first connect, and not for a domain never attached. Its mirrors show
    /// what was on screen when it dropped.
    pub fn has_lost_its_server(&self) -> bool {
        self.inner().map_or(false, |inner| {
            matches!(
                inner.client.connection_phase(),
                ClientConnectionPhase::Reconnecting | ClientConnectionPhase::Suspended
            )
        })
    }

    pub fn resume_reconnect(&self) {
        if let Some(inner) = self.inner() {
            inner.client.resume_reconnect();
        }
    }

    /// An attach is in flight (initial connect or a manual re-attach);
    /// state() still reads Detached until it completes.
    pub fn is_attaching(&self) -> bool {
        self.attaching.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// True for the whole of an attach retry sequence, backoff gaps
    /// included; `is_attaching` is per-attempt and reads false while the
    /// engine waits between attempts.
    pub fn is_attach_retrying(&self) -> bool {
        self.attach_retries
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0
    }

    /// The attempt a running attach retry sequence is on, as `(current,
    /// total)`. `None` when no retry sequence is active or the current one
    /// has not started its first attempt yet.
    pub fn attach_attempt_progress(&self) -> Option<(usize, usize)> {
        if !self.is_attach_retrying() {
            return None;
        }
        self.attach_progress.current()
    }

    pub fn perform_detach(&self) {
        log::info!("detached domain {}", self.local_domain_id);
        let inner = self.inner.lock().unwrap().take();
        if let Some(inner) = inner {
            inner.client.close();
        }
        let mux = Mux::get();
        mux.domain_was_detached(self.local_domain_id);
        wake_thinkterm_frontend();
    }

    pub fn remote_to_local_pane_id(&self, remote_pane_id: TabId) -> Option<TabId> {
        let inner = self.inner()?;
        inner.remote_to_local_pane_id(remote_pane_id)
    }

    /// See [`ClientInner::record_remote_agent_status`].
    pub fn record_remote_agent_status(
        &self,
        remote_pane_id: PaneId,
        status: Option<thinkterm_proto::AgentStatus>,
    ) {
        if let Some(inner) = self.inner() {
            inner.record_remote_agent_status(remote_pane_id, status);
        }
    }

    /// See [`ClientInner::record_remote_foreground_program`].
    pub fn record_remote_foreground_program(
        &self,
        remote_pane_id: PaneId,
        program: Option<thinkterm_proto::ForegroundProgram>,
    ) {
        if let Some(inner) = self.inner() {
            inner.record_remote_foreground_program(remote_pane_id, program);
        }
    }

    pub fn remote_to_local_window_id(&self, remote_window_id: WindowId) -> Option<WindowId> {
        let inner = self.inner()?;
        inner.remote_to_local_window(remote_window_id)
    }

    pub fn local_to_remote_window_id(&self, local_window_id: WindowId) -> Option<WindowId> {
        let inner = self.inner()?;
        inner.local_to_remote_window(local_window_id)
    }

    pub fn local_to_remote_tab_id(&self, local_tab_id: TabId) -> Option<TabId> {
        let inner = self.inner()?;
        inner.local_to_remote_tab(local_tab_id)
    }

    /// Move a mirror at its source, then apply the owner's tab order here.
    pub async fn move_mirrored_tab(
        &self,
        local_window: WindowId,
        pane: &ClientPane,
        index: usize,
    ) -> anyhow::Result<()> {
        let inner = self.inner().context("domain is not attached")?;
        if !pane.belongs_to_client(&inner) {
            bail!("tab belongs to a stale client connection");
        }
        let window_id = inner
            .local_to_remote_window(local_window)
            .context("window has no remote mapping")?;
        let tab_id = pane.remote_tab_id();
        // A reorder needs frontend access only. Terminal input would also
        // claim (and potentially resize) a background tab in TmuxLatest.
        // The local session host need not publish a remote frontend state.
        // The owner checks this client's current access again on MoveTab.
        if !inner.client.is_local_session_host() && inner.remote_frontend_gate().obscures_terminal()
        {
            bail!("terminal is being operated on another device");
        }
        inner
            .client
            .move_tab(codec::MoveTab {
                window_id,
                tab_id,
                index,
            })
            .await?;
        self.resync_after_mutation().await
    }

    pub fn remote_to_local_tab_id(&self, remote_tab_id: TabId) -> Option<TabId> {
        let inner = self.inner()?;
        inner.remote_to_local_tab_id(remote_tab_id)
    }

    pub fn remote_server_id(&self) -> Option<String> {
        self.inner()?.client.remote_server_id()
    }

    pub fn connection_generation(&self) -> Option<u64> {
        Some(self.inner()?.client.connection_generation())
    }

    /// How a connection for plugin frames alone is opened to this domain's
    /// server, while it is attached.
    pub fn plugin_way(&self) -> Option<crate::plugin_link::PluginWay> {
        self.inner()?.client.plugin_way()
    }

    /// Record which terminal this frontend slot is actively presenting. This
    /// is local reconnect metadata only; it is not sent over the wire.
    pub fn set_frontend_recovery_intent(
        &self,
        slot: FrontendRecoverySlot,
        local_tab_id: TabId,
        viewport: &codec::ClientViewport,
    ) -> anyhow::Result<()> {
        let inner = self
            .inner()
            .ok_or_else(|| anyhow!("domain is not attached"))?;
        inner
            .local_to_remote_tab(local_tab_id)
            .ok_or_else(|| anyhow!("tab {local_tab_id} has no remote mapping"))?;
        let mux = Mux::get();
        let window_id = mux
            .window_containing_tab(local_tab_id)
            .ok_or_else(|| anyhow!("tab {local_tab_id} is not attached to a window"))?;
        let workspace = mux
            .get_window(window_id)
            .map(|window| window.get_workspace().to_string())
            .ok_or_else(|| anyhow!("window {window_id} disappeared"))?;
        inner.frontend_recovery_intents.lock().unwrap().insert(
            slot,
            ReconnectRecoveryTarget {
                slot,
                workspace,
                size: viewport.size(),
            },
        );
        Ok(())
    }

    pub fn clear_frontend_recovery_intent(&self, slot: FrontendRecoverySlot) {
        if let Some(inner) = self.inner() {
            inner
                .frontend_recovery_intents
                .lock()
                .unwrap()
                .remove(&slot);
        }
    }

    pub fn pending_frontend_recovery(
        &self,
        slot: FrontendRecoverySlot,
        local_tab_id: TabId,
    ) -> Option<u64> {
        self.inner()?.pending_frontend_recovery(slot, local_tab_id)
    }

    pub fn acknowledge_frontend_recovery(
        &self,
        slot: FrontendRecoverySlot,
        local_tab_id: TabId,
        generation: u64,
    ) -> bool {
        self.inner().is_some_and(|inner| {
            inner.acknowledge_frontend_recovery(slot, local_tab_id, generation)
        })
    }

    pub fn fail_frontend_recovery(
        &self,
        slot: FrontendRecoverySlot,
        local_tab_id: TabId,
        generation: u64,
        reason: impl Into<String>,
    ) -> bool {
        self.inner().is_some_and(|inner| {
            inner.fail_frontend_recovery(slot, local_tab_id, generation, reason.into())
        })
    }

    pub fn remote_viewport_state(&self, local_tab_id: TabId) -> Option<codec::ClientViewportState> {
        let inner = self.inner()?;
        let remote_tab_id = inner.local_to_remote_tab(local_tab_id)?;
        inner.remote_viewport_state(remote_tab_id)
    }

    pub fn owns_remote_viewport(&self, local_tab_id: TabId) -> Option<bool> {
        let inner = self.inner()?;
        let remote_tab_id = inner.local_to_remote_tab(local_tab_id)?;
        inner.owns_remote_viewport(remote_tab_id)
    }

    pub fn remote_access_state(&self) -> Option<codec::FrontendAccessState> {
        self.inner()?.remote_access_state()
    }

    pub fn has_remote_access(&self) -> Option<bool> {
        self.inner()?.has_remote_access()
    }

    pub fn remote_frontend_gate(&self) -> RemoteFrontendGate {
        if self.is_attaching() {
            return RemoteFrontendGate::Connecting;
        }
        self.inner()
            .map(|inner| inner.remote_frontend_gate())
            .unwrap_or(RemoteFrontendGate::Offline)
    }

    pub fn process_remote_access_state(&self, state: codec::FrontendAccessState) {
        log::debug!(
            "domain {}: frontend access mode={:?} owned={} generation={}",
            self.local_domain_id,
            state.mode,
            state.owner.is_some(),
            state.generation,
        );
        let Some(inner) = self.inner() else {
            self.early_remote_state.lock().unwrap().access = Some(state);
            return;
        };
        if !inner.update_remote_access(state.clone()) {
            return;
        }
        Mux::get().notify(MuxNotification::FrontendAccessChanged(
            mux::FrontendAccessState {
                mode: match state.mode {
                    codec::FrontendAccessMode::TmuxLatest => mux::FrontendAccessMode::TmuxLatest,
                    codec::FrontendAccessMode::Handoff => mux::FrontendAccessMode::Handoff,
                },
                owner: state.owner,
                generation: state.generation,
            },
        ));
    }

    pub fn process_remote_viewport_state(&self, state: codec::ClientViewportState) {
        let Some(inner) = self.inner() else {
            self.early_remote_state
                .lock()
                .unwrap()
                .viewports
                .push(state);
            return;
        };
        self.process_remote_access_state(state.access.clone());
        if !inner.update_remote_viewport(state.clone()) {
            return;
        }
        if let Some(local_tab_id) = inner.remote_to_local_tab_id(state.tab_id) {
            Mux::get().notify(MuxNotification::FrontendLeaseChanged(
                mux::FrontendViewportState {
                    tab_id: local_tab_id,
                    owner: state.owner,
                    canonical_size: state.canonical_size,
                    view: state.view.map(|view| mux::FrontendView {
                        scroll: view
                            .scroll
                            .into_iter()
                            .map(|entry| (entry.pane_id, entry.lines_from_bottom))
                            .collect(),
                    }),
                    generation: state.generation,
                    access: mux::FrontendAccessState {
                        mode: match state.access.mode {
                            codec::FrontendAccessMode::TmuxLatest => {
                                mux::FrontendAccessMode::TmuxLatest
                            }
                            codec::FrontendAccessMode::Handoff => mux::FrontendAccessMode::Handoff,
                        },
                        owner: state.access.owner,
                        generation: state.access.generation,
                    },
                },
            ));
        }
    }

    pub fn get_client_inner_for_domain(domain_id: DomainId) -> anyhow::Result<Arc<ClientInner>> {
        let mux = Mux::get();
        let domain = mux
            .get_domain(domain_id)
            .ok_or_else(|| anyhow!("invalid domain id {}", domain_id))?;
        let domain = domain
            .downcast_ref::<Self>()
            .ok_or_else(|| anyhow!("domain {} is not a ClientDomain", domain_id))?;

        if let Some(inner) = domain.inner() {
            Ok(inner)
        } else {
            bail!("domain has no assigned client");
        }
    }

    /// The reader in the mux may have decided to give up on one or
    /// more tabs at the time that a disconnect was detected, and
    /// it's also possible that another client connected and adjusted
    /// the set of tabs since we were connected, so we need to re-sync.
    /// Take up a connection that was re-established after an outage.
    ///
    /// This is the funnel every automatic reconnect passes through, so it has
    /// to do everything a first attach does and not only re-pull the panes.
    pub async fn reattach(
        domain_id: DomainId,
        connection_generation: u64,
        ui: ConnectionUI,
    ) -> anyhow::Result<bool> {
        let inner = Self::get_client_inner_for_domain(domain_id)?;
        if inner.client.connection_generation() != connection_generation {
            bail!("generation {connection_generation} was superseded before reattach began");
        }
        // Held for the whole reattach. The reader releases the pushes it
        // buffered during registration the moment SetClientId is answered,
        // and a replacement server sends plenty (its restore adds tabs);
        // each used to run a resync that made a local window for every
        // remote window *before* this function rebound them into the
        // windows it had retained, and then this made its own set on top:
        // duplicates nobody removed. Deferred, and run once at the end --
        // or, for a replaced server, once the frontend has confirmed the
        // recovered geometry (the barrier takes the guard over).
        let mut structure = Some(inner.begin_structure_mutation());
        let prior_server_id = inner.ready_server_id();
        let recovery_targets = inner.recovery_targets();
        inner.begin_remote_generation();
        let domain = Mux::get()
            .get_domain(domain_id)
            .ok_or_else(|| anyhow!("domain {domain_id} disappeared during reattach"))?;

        ui.output_str("Checking server version and restoring client identity\n");
        let server = match inner.client.verify_version_compat(&ui).await {
            Ok(server) => server,
            Err(err) => {
                // A version mismatch cannot be fixed by reconnecting: the
                // transport comes up fine every time and this check fails
                // every time. Tell the reconnect loop to surface it and
                // stop, instead of cycling "Reconnecting..." forever.
                if err
                    .downcast_ref::<crate::client::IncompatibleVersionError>()
                    .is_some()
                {
                    inner.client.set_fatal_connection_error(format!("{err:#}"));
                }
                return Err(err);
            }
        };
        let server_replaced =
            server_runtime_replaced(prior_server_id.as_deref(), &server.server_id);
        if inner.client.connection_generation() != connection_generation {
            bail!("generation {connection_generation} was superseded during registration");
        }
        inner.forget_lease_generations();

        // A reconnect begins a new connection generation. The revision
        // baseline, any old connection-scoped presentation overlay, and the
        // Spaces a local disconnect hid all belong to the connection that just
        // died — and this is the "next connect" the Disconnect menu item
        // promises. Announced first so the tree below, and any push that
        // overtakes it, is measured against this connection; a push that beats
        // the announcement is at worst dropped as stale and put right by that
        // same fetch.
        deliver_thinkterm_connected(domain.domain_name(), connection_generation);

        // Pull the tree exactly as a first attach does. Pushes only carry what
        // changes from now on, so without this the sidebar would keep showing
        // whatever it held when the link dropped. Ordinary RPCs remain behind
        // the registration barrier until SetClientId has been acknowledged.
        let client = domain
            .downcast_ref::<ClientDomain>()
            .ok_or_else(|| anyhow!("domain {domain_id} changed type during reattach"))?;
        let tree = inner
            .client
            .get_thinkterm_tree()
            .await
            .with_context(|| {
                format!(
                    "fetching the ThinkTerm tree after reconnecting to {}",
                    client.config.name()
                )
            })?
            .tree;
        deliver_thinkterm_tree(&client.config, tree.clone());

        // The session server of this machine has no layout of its own to
        // restore from: a replacement is empty, and the terminals the old
        // one held are gone. Their mirrors are dropped once this attach is
        // through, and the GUI rebuilds the visible Space from its layout
        // store, as it does for any window whose mux window died.
        let host_replaced = server_replaced && client.is_local_session_host();
        if host_replaced {
            log::warn!(
                "session server for domain {domain_id} was replaced; its terminals are gone, \
                 the visible Space is rebuilt from the local layout store",
            );
            inner.forget_dead_runtime_bindings();
        }
        let mut restored_targets = Vec::new();
        if server_replaced && !host_replaced {
            inner.remember_recovery_targets(&recovery_targets);
            log::info!(
                "domain {domain_id}: mux runtime changed; restoring {} visible workspaces",
                recovery_targets.len()
            );
            let mut used_fallback = false;
            let mut restored_workspaces = HashMap::<String, String>::new();
            for target in &recovery_targets {
                if let Some(restored_workspace) = restored_workspaces.get(&target.workspace) {
                    restored_targets.push(ReconnectRecoveryTarget {
                        slot: target.slot,
                        workspace: restored_workspace.clone(),
                        size: target.size,
                    });
                    continue;
                }
                let preferred_thread_id = thread_id_for_workspace(&tree, &target.workspace);
                if preferred_thread_id.is_none() && used_fallback {
                    continue;
                }
                used_fallback |= preferred_thread_id.is_none();
                let response = inner
                    .client
                    .ensure_thinkterm_thread(codec::EnsureThinkTermThread {
                        preferred_thread_id,
                        size: target.size,
                    })
                    .await
                    .with_context(|| {
                        format!(
                            "restoring visible ThinkTerm workspace {} on replacement mux",
                            target.workspace
                        )
                    })?;
                restored_workspaces.insert(target.workspace.clone(), response.workspace.clone());
                restored_targets.push(ReconnectRecoveryTarget {
                    slot: target.slot,
                    workspace: response.workspace,
                    size: target.size,
                });
            }
        }

        let replacement_session = if server_replaced {
            let state = inner
                .client
                .get_thinkterm_session_state()
                .await
                .context("fetching replacement mux topology snapshot")?;
            deliver_thinkterm_session(client.config.name(), connection_generation, state.clone());
            Some(state)
        } else {
            None
        };
        let panes = inner.client.list_panes().await?;
        let live_tab_panes = remote_tab_panes(&panes.tabs);
        if server_replaced && !restored_targets.is_empty() {
            let live_workspaces = panes
                .tabs
                .iter()
                .filter_map(pane_node_workspace)
                .collect::<HashSet<_>>();
            for target in &restored_targets {
                if !live_workspaces.contains(target.workspace.as_str()) {
                    bail!(
                        "replacement mux did not materialize restored workspace {}",
                        target.workspace
                    );
                }
            }
        }
        let mut replacement = None;
        if server_replaced && !host_replaced {
            if restored_targets.is_empty() {
                bail!(
                    "replacement mux has no visible frontend workspace to restore for generation {connection_generation}"
                );
            }
            // Do not discard the old id maps until every Ensure and the first
            // authoritative ListPanes have succeeded. A failure before this
            // point must leave enough information for the retry to identify
            // the frontend's selected Thread and current size.
            replacement = Some(inner.prepare_server_replacement());
        }
        if let Err(err) =
            Self::process_pane_list(Arc::clone(&inner), panes, None, true, replacement.as_mut())
        {
            // Windows this attempt made before failing would otherwise
            // outlive it, as the ones a push-driven resync made used to.
            if let Some(replacement) = replacement.as_ref() {
                discard_replacement_windows(&inner, &replacement.created_windows);
            }
            return Err(err);
        }

        let created_windows = replacement
            .as_ref()
            .map(|state| state.created_windows.clone())
            .unwrap_or_default();
        if let Some(replacement) = replacement {
            {
                let _activity = mux::activity::Activity::new();
                let mux = Mux::get();
                for tab_id in replacement.old_tabs {
                    let Some(tab) = mux.get_tab(tab_id) else {
                        continue;
                    };
                    // Removing a tab calls Pane::kill on every pane in it,
                    // and ClientPane::kill reports the remote id it recorded
                    // -- an id from the DEAD runtime. The replacement
                    // allocates ids from scratch, so that id can name an
                    // unrelated live pane on the new server. These mirrors
                    // are being discarded, not closed: keep the server out
                    // of it.
                    //
                    // Only mirrors of a *replaced* runtime qualify. A retried
                    // replacement can leave current-runtime panes in an old
                    // tab -- process_pane_list re-adopts those same Arcs into
                    // the new topology -- and the latch is one-shot, cleared
                    // only by a kill that actually reaches the pane. Arming
                    // one of those would swallow the user's next deliberate
                    // close and leak the remote pane for the session.
                    let connected_server_id = inner.client.remote_server_id();
                    for pane in tab.iter_all_panes() {
                        if pane.domain_id() != inner.local_domain_id {
                            continue;
                        }
                        if mux.get_pane(pane.pane_id()).is_none() {
                            continue;
                        }
                        if let Some(client_pane) = pane.downcast_ref::<ClientPane>() {
                            if !client_pane.belongs_to_remote_server(connected_server_id.as_deref())
                            {
                                client_pane.ignore_next_kill();
                            }
                        }
                    }
                    mux.remove_tab(tab_id);
                }
            }
            Mux::get().prune_dead_windows();
        }

        // Before the server-replaced early return below: both reconnect
        // shapes must reconcile agent statuses, or everything that changed
        // while disconnected (agent finished, exited, started) stays wrong
        // until the pane next changes state.
        if let Err(err) = client.fetch_agent_statuses().await {
            log::warn!("failed to fetch agent statuses on reattach: {err:#}");
        }
        if let Err(err) = client.fetch_foreground_programs().await {
            log::warn!("failed to fetch foreground programs on reattach: {err:#}");
        }
        // And once more a little later. Pushes are handled in tasks of
        // their own, so one sent after this snapshot can be applied before
        // it and be overwritten by the older value; nothing corrects that
        // until the status next changes, which an agent left idle -- a
        // Codex waiting since before the machine slept -- may not do for
        // hours: its card and its row stay gone.
        promise::spawn::spawn(async move {
            smol::Timer::after(REATTACH_RECHECK).await;
            let Some(domain) = Mux::get().get_domain(domain_id) else {
                return;
            };
            let Some(client) = domain.downcast_ref::<ClientDomain>() else {
                return;
            };
            if client.connection_generation() != Some(connection_generation) {
                return;
            }
            if let Err(err) = client.fetch_agent_statuses().await {
                log::debug!("agent statuses after reattach: {err:#}");
            }
            if let Err(err) = client.fetch_foreground_programs().await {
                log::debug!("foreground programs after reattach: {err:#}");
            }
        })
        .detach();

        if server_replaced && !host_replaced {
            let active_remote_tabs = replacement_session
                .as_ref()
                .map(active_remote_tabs_by_workspace)
                .unwrap_or_default();
            // The old and replacement tabs briefly coexist in the retained
            // local window. Resolve both the retained local window and its
            // authoritative replacement tab only after the old mirror has
            // been removed. Passing this exact pair to the GUI is important:
            // its cached active tab can still name the removed mirror for one
            // notification turn, and merely asking "is your active tab in this
            // set?" can otherwise miss the only post-barrier geometry request.
            let mux = Mux::get();
            let mut frontend_targets = Vec::new();
            for target in &restored_targets {
                let authoritative_tab = active_remote_tabs
                    .get(&target.workspace)
                    .and_then(|remote_tab_id| inner.remote_to_local_tab_id(*remote_tab_id));
                let fallback_tab = || {
                    mux.iter_windows_in_workspace(&target.workspace)
                        .into_iter()
                        .filter_map(|window_id| mux.get_window(window_id))
                        .flat_map(|window| window.iter().cloned().collect::<Vec<_>>())
                        .find(|tab| inner.local_to_remote_tab(tab.tab_id()).is_some())
                        .map(|tab| tab.tab_id())
                };
                let Some(local_tab_id) = authoritative_tab.or_else(fallback_tab) else {
                    continue;
                };
                let Some(window_id) = mux.window_containing_tab(local_tab_id) else {
                    continue;
                };
                let Some(mut window) = mux.get_window_mut(window_id) else {
                    continue;
                };
                if window.get_workspace() != target.workspace {
                    continue;
                }
                let Some(index) = window.idx_by_id(local_tab_id) else {
                    continue;
                };
                window.save_and_then_set_active(index);
                frontend_targets.push(ThinkTermFrontendRecoveryTarget {
                    slot: target.slot,
                    window_id,
                    tab_id: local_tab_id,
                });
            }
            if frontend_targets.is_empty() {
                discard_replacement_windows(&inner, &created_windows);
                bail!(
                    "replacement mux restored no active frontend tab for generation {connection_generation}"
                );
            }
            frontend_targets
                .sort_unstable_by_key(|target| (target.slot, target.window_id, target.tab_id));
            frontend_targets.dedup();
            let recovery_targets = frontend_targets
                .iter()
                .map(|target| (target.slot, target.tab_id));
            inner.begin_frontend_recovery(
                connection_generation,
                recovery_targets,
                structure.take(),
            );
            if inner.client.connection_generation() != connection_generation {
                discard_replacement_windows(&inner, &created_windows);
                bail!("generation {connection_generation} was superseded during topology sync");
            }
            // TabAddedToWindow is emitted while process_pane_list is still
            // assembling the replacement. A fast GUI can therefore publish
            // before begin_frontend_recovery and have that ACK ignored. Make
            // one explicit post-barrier request using the replacement local
            // ids; the generation check in the frontend rejects late work.
            request_thinkterm_frontend_recovery(domain_id, connection_generation, frontend_targets);
            // The TUI uses the ordinary wake hook to break out of its blocking
            // input poll and publish its current CellGrid.
            wake_thinkterm_frontend();
            return Ok(false);
        }

        // SetClientId deliberately does not restore ownership.  Re-advertise
        // the exact geometry this frontend rendered before the outage so the
        // server can return current access state for the new live session.
        // SetClientViewport is non-claiming: if another device took over while
        // we were offline, it remains the owner.
        let reported = inner.reported_viewports_for_live_tabs();
        log::debug!(
            "re-reporting {} viewports after reconnecting to domain {domain_id} (live tabs {})",
            reported.len(),
            inner.remote_to_local_tab.lock().unwrap().len()
        );
        // A recorded viewport can be out of date: a pane it names may
        // have gone while the transport was down. Replayed as it is, the
        // server refuses it every time, and treating that refusal as a
        // failed reattach made the client reconnect and replay the same
        // entry without end, until the process was restarted.
        for remote_tab_id in reported {
            if let Some(state) = inner
                .restore_reported_viewport(
                    remote_tab_id,
                    live_tab_panes.get(&remote_tab_id),
                    client.config.name(),
                )
                .await?
            {
                client.process_remote_viewport_state(state);
            }
        }
        if !inner.remote_to_local_tab.lock().unwrap().is_empty()
            && inner.remote_access_state().is_none()
        {
            bail!(
                "the reconnected mux session did not return frontend access state; \
                 refusing to mark generation {connection_generation} ready"
            );
        }

        if inner.client.connection_generation() != connection_generation {
            bail!("generation {connection_generation} was superseded during topology sync");
        }
        inner.mark_server_recovered();
        if host_replaced {
            let sink = *LOCAL_SESSION_HOST_REPLACED_SINK.lock().unwrap();
            match sink {
                Some(sink) => sink(domain_id),
                None => inner.reap_dead_runtime_mirrors(),
            }
        }
        Ok(true)
    }

    fn enqueue_resync(&self, kind: ResyncRequestKind) -> ResyncTicket {
        let (ticket, start_driver, wake) = self
            .resync_coordinator
            .lock()
            .unwrap()
            .request(kind, Instant::now());
        if let Some(wake) = wake {
            let _ = wake.send(());
        }
        if start_driver {
            let domain_id = self.local_domain_id;
            promise::spawn::spawn_into_main_thread(async move {
                ClientDomain::run_resync_driver(domain_id).await
            })
            .detach();
        }
        ticket
    }

    async fn await_resync_ticket(
        &self,
        ticket: ResyncTicket,
    ) -> anyhow::Result<(SharedResyncCompletion, bool)> {
        let result = ticket
            .receiver
            .await
            .map_err(|_| anyhow!("resync coordinator stopped before completing"))?;
        let completion = result.map_err(|message| anyhow!(message.to_string()))?;
        Ok((completion, ticket.joined_existing))
    }

    async fn coordinated_resync(
        &self,
        kind: ResyncRequestKind,
    ) -> anyhow::Result<(SharedResyncCompletion, bool)> {
        let ticket = self.enqueue_resync(kind);
        self.await_resync_ticket(ticket).await
    }

    async fn run_resync_driver(domain_id: DomainId) {
        let mut guard = ResyncDriverGuard {
            domain_id,
            armed: true,
        };
        loop {
            let action = {
                let Some(mux) = Mux::try_get() else { return };
                let Some(domain) = mux.get_domain(domain_id) else {
                    return;
                };
                let Some(domain) = domain.downcast_ref::<ClientDomain>() else {
                    return;
                };
                let action = domain
                    .resync_coordinator
                    .lock()
                    .unwrap()
                    .next_action(Instant::now());
                action
            };

            match action {
                ResyncDriverAction::Stop => {
                    guard.armed = false;
                    return;
                }
                ResyncDriverAction::Wait { delay, wake } => {
                    smol::future::or(
                        async move {
                            smol::Timer::after(delay).await;
                        },
                        async move {
                            let _ = wake.await;
                        },
                    )
                    .await;
                }
                ResyncDriverAction::Run(generation) => {
                    let result = {
                        let domain = Mux::try_get().and_then(|mux| mux.get_domain(domain_id));
                        match domain {
                            Some(domain) => match domain.downcast_ref::<ClientDomain>() {
                                Some(domain) => domain.resync_once().await,
                                None => Ok(ResyncOutcome::NoClient),
                            },
                            None => Ok(ResyncOutcome::NoClient),
                        }
                    };
                    let shared = result
                        .map(|outcome| SharedResyncCompletion {
                            generation,
                            outcome,
                        })
                        .map_err(|err| Arc::<str>::from(format!("{err:#}")));
                    if let Err(err) = &shared {
                        log::warn!("resync generation {generation} failed: {err}");
                    }

                    let Some(mux) = Mux::try_get() else { return };
                    let Some(domain) = mux.get_domain(domain_id) else {
                        return;
                    };
                    let Some(domain) = domain.downcast_ref::<ClientDomain>() else {
                        return;
                    };
                    domain.resync_coordinator.lock().unwrap().finish(
                        generation,
                        shared,
                        Instant::now(),
                    );
                }
            }
        }
    }

    /// Immediate single-flight resync. Concurrent callers join the active
    /// generation instead of issuing parallel ListPanes snapshots.
    pub async fn resync(&self) -> anyhow::Result<()> {
        self.coordinated_resync(ResyncRequestKind::Immediate)
            .await?;
        Ok(())
    }

    async fn resync_after_mutation(&self) -> anyhow::Result<()> {
        self.coordinated_resync(ResyncRequestKind::MutationCatchup)
            .await?;
        Ok(())
    }

    /// Resolve a pane-scoped push without losing it behind an older in-flight
    /// snapshot. If that generation still did not materialize the pane, all
    /// such callers share exactly one fresh trailing pass. A structure
    /// mutation can deliberately defer both passes; its guard owns the later
    /// catch-up, so that existing narrow window can still leave this push
    /// unmapped.
    pub(crate) async fn resync_for_remote_pane(&self, pane_id: PaneId) -> anyhow::Result<()> {
        let (completion, joined_existing) = self
            .coordinated_resync(ResyncRequestKind::Immediate)
            .await?;
        if completion.outcome == ResyncOutcome::Applied
            && joined_existing
            && !self.remote_pane_is_materialized(pane_id)
        {
            self.coordinated_resync(ResyncRequestKind::FreshAfter(completion.generation))
                .await?;
        }
        Ok(())
    }

    fn remote_pane_is_materialized(&self, remote_pane_id: PaneId) -> bool {
        self.remote_to_local_pane_id(remote_pane_id)
            .and_then(|local_pane_id| Mux::try_get()?.get_pane(local_pane_id))
            .is_some()
    }

    /// Rate-limited trailing resync for topology-only push notifications.
    /// The coordinator serializes it with every active pass and coalesces a
    /// burst into one generation; immediate mapping recovery can wake and
    /// upgrade a pending 500ms timer.
    pub async fn resync_throttled(&self) -> anyhow::Result<()> {
        self.coordinated_resync(ResyncRequestKind::Background)
            .await?;
        Ok(())
    }

    async fn resync_once(&self) -> anyhow::Result<ResyncOutcome> {
        if let Some(inner) = self.inner() {
            // A spawn/split response is about to install the mappings for
            // the very structures this resync would otherwise see as
            // unmapped (and duplicate). Defer; the mutation's guard runs a
            // catch-up resync when it completes. Checked again after the
            // round-trip because a mutation may have started while the
            // ListPanes request was in flight.
            if inner.structure_mutation_in_flight() {
                inner.defer_resync();
                return Ok(ResyncOutcome::Deferred);
            }
            let panes = inner.client.list_panes().await?;
            if inner.structure_mutation_in_flight() {
                inner.defer_resync();
                return Ok(ResyncOutcome::Deferred);
            }
            Self::process_pane_list(inner, panes, None, false, None)?;
            // Catch-up only: steady-state updates arrive as pushed
            // AgentStatusChanged PDUs. With detection off on this side
            // there is no consumer for the answer, so skip the RPC --
            // it walks the server's whole pane list on its main thread.
            if mux::agent_status::detection_enabled() {
                if let Err(err) = self.fetch_agent_statuses().await {
                    log::warn!(
                        "domain {}: agent status refresh failed: {}",
                        self.local_domain_id,
                        attach_failure(&err)
                    );
                }
            }
            // The same for tab icons, on their own switch.
            if mux::foreground_program::enabled() {
                if let Err(err) = self.fetch_foreground_programs().await {
                    log::warn!(
                        "domain {}: foreground program refresh failed: {}",
                        self.local_domain_id,
                        attach_failure(&err)
                    );
                }
            }
            return Ok(ResyncOutcome::Applied);
        }
        Ok(ResyncOutcome::NoClient)
    }

    pub async fn list_import_sessions(
        &self,
        source: String,
    ) -> anyhow::Result<codec::ListImportSessionsResponse> {
        let inner = self.inner().ok_or_else(|| anyhow!("domain is not attached"))?;
        inner
            .client
            .list_import_sessions(codec::ListImportSessions { source })
            .await
    }

    pub async fn preview_import_session(
        &self,
        source: String,
        session: String,
    ) -> anyhow::Result<codec::PreviewImportSessionResponse> {
        let inner = self.inner().ok_or_else(|| anyhow!("domain is not attached"))?;
        inner
            .client
            .preview_import_session(codec::PreviewImportSession { source, session })
            .await
    }

    pub async fn get_import_session_status(
        &self,
        request_id: String,
    ) -> anyhow::Result<codec::ImportSessionStatus> {
        let inner = self.inner().ok_or_else(|| anyhow!("domain is not attached"))?;
        Ok(inner
            .client
            .get_import_session_status(codec::GetImportSessionStatus { request_id })
            .await?
            .status)
    }

    pub async fn import_session(
        &self,
        request: codec::ImportSessionRequest,
    ) -> anyhow::Result<codec::ImportSessionResponse> {
        let inner = self.inner().ok_or_else(|| anyhow!("domain is not attached"))?;
        let response = inner.client.import_session(request).await?;
        // A committed handoff is successful even if a subsequent refresh
        // loses the connection. Reattaching recovers the owner's new panes.
        if let Err(err) = self.fetch_thinkterm_tree().await {
            log::warn!("refreshing the tree after session import: {err:#}");
        }
        if let Err(err) = self.resync_after_mutation().await {
            log::warn!("refreshing panes after session import: {err:#}");
        }
        Ok(response)
    }

    /// Send mutations of the server's ThinkTerm sidebar tree, hand the
    /// authoritative result to the sink and return it to the initiating
    /// workflow.  Returning the tree lets destructive callers wait for an
    /// explicit server acknowledgement before tearing down the transport that
    /// carries the request.
    pub async fn mutate_thinkterm_tree(
        &self,
        ops: Vec<codec::TreeOp>,
    ) -> anyhow::Result<codec::ThinkTermTree> {
        let inner = self
            .inner()
            .ok_or_else(|| anyhow!("domain is not attached"))?;
        let response = inner
            .client
            .mutate_thinkterm_tree(codec::MutateThinkTermTree { ops })
            .await?;
        let tree = response.tree;
        deliver_thinkterm_tree(&self.config, tree.clone());
        Ok(tree)
    }

    /// Reconcile the mirrored agent statuses with the server's. Late-
    /// attaching clients would otherwise only learn of *future* status
    /// changes; this closes the cold-start gap on attach, resync and
    /// reconnect. The snapshot is authoritative in both directions: a
    /// mirror the response does not mention is cleared, so an agent that
    /// exited while this client was disconnected does not survive as a
    /// phantom.
    ///
    /// Ordering: this snapshot can interleave with live pushes in either
    /// direction. Every server-side mutation of a published status enqueues
    /// its own trailing AgentStatusChanged on the same dispatch channel (the
    /// one deliberate exception, the PaneRemoved eviction, is always
    /// followed by the PaneRemoved PDU itself), and a pane pushed while the
    /// snapshot was on its way keeps that push (`RemoteMirror`) rather than
    /// the snapshot's older word. `reattach` asks again a few seconds later
    /// besides. Any future silent registry mutation without a paired PDU
    /// would make a stale snapshot permanent.
    pub async fn fetch_agent_statuses(&self) -> anyhow::Result<()> {
        let inner = self
            .inner()
            .ok_or_else(|| anyhow!("domain is not attached"))?;
        let asked = inner.remote_agent_statuses.lock().unwrap().mark();
        let response = inner.client.get_agent_statuses().await?;
        // Retain the snapshot keyed by *remote* pane id before any local
        // mapping is attempted: on attach this fetch typically runs while
        // the mirrors are still being materialized, and a status that
        // cannot map yet must wait for its pane (`ClientPane::new` seeds
        // from this map), not evaporate. A pane pushed while it was on its
        // way keeps the push (`RemoteMirror::take_snapshot`).
        let snapshot: std::collections::HashMap<PaneId, thinkterm_proto::AgentStatus> = response
            .statuses
            .into_iter()
            .map(|entry| (entry.pane_id, entry.status))
            .collect();
        let remote = inner
            .remote_agent_statuses
            .lock()
            .unwrap()
            .take_snapshot(snapshot, asked);
        let mut desired: std::collections::HashMap<PaneId, thinkterm_proto::AgentStatus> = remote
            .into_iter()
            .filter_map(|(remote_pane, status)| {
                inner
                    .remote_to_local_pane_id(remote_pane)
                    .map(|local| (local, status))
            })
            .collect();
        let mux = Mux::get();
        let mut changed = Vec::new();
        for pane in mux.iter_panes() {
            if pane.domain_id() != self.local_domain_id {
                continue;
            }
            let Some(client_pane) = pane.downcast_ref::<ClientPane>() else {
                continue;
            };
            let target = desired.remove(&pane.pane_id());
            if pane.agent_status() != target {
                client_pane.set_agent_status(target);
                changed.push(pane.pane_id());
            }
        }
        // This runs in an ordinary spawned task, never inside a Mux
        // subscriber callback, so notifying here is safe.
        for pane_id in changed {
            Mux::notify_from_any_thread(MuxNotification::AgentStatusChanged(pane_id));
        }
        Ok(())
    }

    /// Reconcile the mirrored foreground programs with the server's, on the
    /// same terms as [`Self::fetch_agent_statuses`]: the snapshot is kept by
    /// remote pane id for mirrors not yet made, and is authoritative both
    /// ways for the ones that exist. It converges against live pushes for
    /// the same reason: every change the server publishes is followed by
    /// its own ForegroundProgramChanged on the same channel.
    pub async fn fetch_foreground_programs(&self) -> anyhow::Result<()> {
        let inner = self
            .inner()
            .ok_or_else(|| anyhow!("domain is not attached"))?;
        let asked = inner.remote_foreground_programs.lock().unwrap().mark();
        let response = inner.client.get_foreground_programs().await?;
        let snapshot: std::collections::HashMap<PaneId, thinkterm_proto::ForegroundProgram> =
            response
                .programs
                .into_iter()
                .map(|entry| (entry.pane_id, entry.program))
                .collect();
        let remote = inner
            .remote_foreground_programs
            .lock()
            .unwrap()
            .take_snapshot(snapshot, asked);
        let mut desired: std::collections::HashMap<PaneId, thinkterm_proto::ForegroundProgram> =
            remote
                .into_iter()
                .filter_map(|(remote_pane, program)| {
                    inner
                        .remote_to_local_pane_id(remote_pane)
                        .map(|local| (local, program))
                })
                .collect();
        let mux = Mux::get();
        let mut changed = Vec::new();
        for pane in mux.iter_panes() {
            if pane.domain_id() != self.local_domain_id {
                continue;
            }
            let Some(client_pane) = pane.downcast_ref::<ClientPane>() else {
                continue;
            };
            let target = desired.remove(&pane.pane_id());
            if pane.foreground_program() != target {
                client_pane.set_foreground_program(target);
                changed.push(pane.pane_id());
            }
        }
        for pane_id in changed {
            Mux::notify_from_any_thread(MuxNotification::ForegroundProgramChanged(pane_id));
        }
        Ok(())
    }

    /// Pull the server's tree and hand it to the sink. Used on attach and
    /// whenever a client wants to force a resync of the sidebar structure.
    pub async fn fetch_thinkterm_tree(&self) -> anyhow::Result<()> {
        let inner = self
            .inner()
            .ok_or_else(|| anyhow!("domain is not attached"))?;
        let response = inner.client.get_thinkterm_tree().await?;
        deliver_thinkterm_tree(&self.config, response.tree);
        Ok(())
    }

    /// Pull the mux server's authoritative tree-plus-live-topology view.
    pub async fn fetch_thinkterm_session_state(
        &self,
    ) -> anyhow::Result<codec::ThinkTermSessionState> {
        let inner = self
            .inner()
            .ok_or_else(|| anyhow!("domain is not attached"))?;
        let state = inner.client.get_thinkterm_session_state().await?;
        deliver_thinkterm_session(
            self.config.name(),
            inner.client.connection_generation(),
            state.clone(),
        );
        Ok(state)
    }

    /// A fresh attach mirrors each server window with its first tab
    /// selected. The server knows which tab each one had -- the last that
    /// any client focused there -- and its session view says which; select
    /// those, as the recovery of a replacement runtime does. A window no
    /// Thread owns is not in that view and keeps its first tab, and so does
    /// `primary_window_id`: a frontend may be showing that one already, and
    /// has sized the tab it was showing, not the one this would pick.
    async fn select_server_active_tabs(
        &self,
        primary_window_id: Option<WindowId>,
    ) -> anyhow::Result<()> {
        let inner = self
            .inner()
            .ok_or_else(|| anyhow!("domain is not attached"))?;
        let state = inner.client.get_thinkterm_session_state().await?;
        let mux = Mux::get();
        for tab in state
            .projects
            .iter()
            .flat_map(|project| &project.threads)
            .flat_map(|thread| &thread.tabs)
            .filter(|tab| tab.is_active)
        {
            let Some(local_tab_id) = inner.remote_to_local_tab_id(tab.tab_id) else {
                continue;
            };
            let Some(window_id) = mux.window_containing_tab(local_tab_id) else {
                continue;
            };
            if Some(window_id) == primary_window_id {
                continue;
            }
            let Some(mut window) = mux.get_window_mut(window_id) else {
                continue;
            };
            if let Some(index) = window.idx_by_id(local_tab_id) {
                window.set_active_without_saving(index);
            }
        }
        Ok(())
    }

    /// Ask the authoritative mux server to choose (or create) a landing
    /// Thread and ensure that its workspace contains a live terminal.  The
    /// following resync installs the remote-to-local tab and pane mappings so
    /// callers can immediately render the returned Thread.
    pub async fn ensure_thinkterm_thread(
        &self,
        preferred_thread_id: Option<codec::TtThreadId>,
        size: wezterm_term::TerminalSize,
    ) -> anyhow::Result<codec::EnsureThinkTermThreadResponse> {
        let inner = self
            .inner()
            .ok_or_else(|| anyhow!("domain is not attached"))?;
        let response = inner
            .client
            .ensure_thinkterm_thread(codec::EnsureThinkTermThread {
                preferred_thread_id,
                size,
            })
            .await?;
        self.resync().await?;
        Ok(response)
    }

    fn translate_client_viewport(
        &self,
        viewport: codec::ClientViewport,
    ) -> anyhow::Result<codec::ClientViewport> {
        Ok(match viewport {
            codec::ClientViewport::CellGrid { size } => codec::ClientViewport::CellGrid { size },
            codec::ClientViewport::Native { size, panes } => {
                let mut remote_panes = Vec::with_capacity(panes.len());
                for pane in panes {
                    let local = Mux::get()
                        .get_pane(pane.pane_id)
                        .ok_or_else(|| anyhow!("no such local pane {}", pane.pane_id))?;
                    let remote = local
                        .downcast_ref::<ClientPane>()
                        .filter(|client| client.domain_id() == self.local_domain_id)
                        .ok_or_else(|| {
                            anyhow!("pane {} is not owned by this domain", pane.pane_id)
                        })?
                        .remote_pane_id();
                    remote_panes.push(codec::ClientPaneViewport {
                        pane_id: remote,
                        size: pane.size,
                        frame: pane.frame,
                    });
                }
                codec::ClientViewport::Native {
                    size,
                    panes: remote_panes,
                }
            }
        })
    }

    /// Summarize an outgoing viewport for the `zoomtrace` log target, using
    /// the remote pane ids so a GUI record can be lined up with the mux
    /// server's `srv.viewport.recv` for the same PDU.
    fn viewport_trace(viewport: &codec::ClientViewport) -> String {
        match viewport {
            codec::ClientViewport::CellGrid { size } => {
                format!("kind=cellgrid out={}", mux::geometrytrace::size(size))
            }
            codec::ClientViewport::Native { size, panes } => format!(
                "kind=native out={} out_panes=[{}]",
                mux::geometrytrace::size(size),
                panes
                    .iter()
                    .map(|pane| format!(
                        "r{}:pty={} frame={}",
                        pane.pane_id,
                        mux::geometrytrace::size(&pane.size),
                        mux::geometrytrace::size(&pane.frame)
                    ))
                    .collect::<Vec<_>>()
                    .join(" ")
            ),
        }
    }

    fn local_tab_geometry_trace(local_tab_id: TabId) -> String {
        Mux::get()
            .get_tab(local_tab_id)
            .map(|tab| tab.geometry_trace())
            .unwrap_or_else(|| "<no local tab>".to_string())
    }

    /// Report the viewport for a locally mirrored tab to the frontend mux.
    pub async fn set_client_viewport(
        &self,
        local_tab_id: TabId,
        viewport: codec::ClientViewport,
    ) -> anyhow::Result<codec::ClientViewportState> {
        let inner = self
            .inner()
            .ok_or_else(|| anyhow!("domain is not attached"))?;
        let remote_tab_id = inner
            .local_to_remote_tab(local_tab_id)
            .ok_or_else(|| anyhow!("tab {local_tab_id} has no remote mapping"))?;
        let viewport = self.translate_client_viewport(viewport)?;
        // Recorded as it is sent, not once the server has answered: a
        // reconnect replays the record (`reattach`), and a replay of the
        // one before, sent while this one is still on its way, reaches the
        // server after it and leaves the server with the older geometry.
        // The send below queues the request before it first waits.
        let report = inner
            .reported_viewports
            .lock()
            .unwrap()
            .sent(remote_tab_id, viewport.clone());
        let started_at = Instant::now();
        if mux::geometrytrace::trace_enabled() {
            let summary = Self::viewport_trace(&viewport);
            let geometry = Self::local_tab_geometry_trace(local_tab_id);
            mux::zoom_trace!(
                "gui.viewport.send rpc=set tab={local_tab_id}/r{remote_tab_id} gen={} \
                 {summary} | {geometry}",
                inner.client.connection_generation()
            );
        }
        let result = inner
            .client
            .set_client_viewport(codec::SetClientViewport {
                tab_id: remote_tab_id,
                viewport,
            })
            .await;
        inner
            .reported_viewports
            .lock()
            .unwrap()
            .replied(remote_tab_id, report, &result);
        mux::zoom_trace!(
            "gui.viewport.ack rpc=set tab={local_tab_id}/r{remote_tab_id} ok={} elapsed={:?}",
            result.is_ok(),
            started_at.elapsed()
        );
        let state = match result {
            Ok(state) => {
                inner
                    .viewport_latency
                    .lock()
                    .unwrap()
                    .record_success(started_at.elapsed());
                state
            }
            Err(err) => {
                inner
                    .viewport_latency
                    .lock()
                    .unwrap()
                    .record_failure(Instant::now());
                return Err(err);
            }
        };
        self.process_remote_viewport_state(state.clone());
        Ok(state)
    }

    /// Offer what this renderer is looking at, for other renderers on the same
    /// tab to follow. The server ignores it unless this client owns the tab's
    /// viewport, so it is safe to send whenever the view changes.
    /// `view` must already carry pane ids in the server's namespace — see
    /// `ClientPane::remote_pane_id`, which the caller has in hand while it is
    /// reading each pane's scroll position anyway.
    pub async fn set_client_view(
        &self,
        local_tab_id: TabId,
        view: codec::ClientView,
    ) -> anyhow::Result<()> {
        let inner = self
            .inner()
            .ok_or_else(|| anyhow!("domain is not attached"))?;
        let remote_tab_id = inner
            .local_to_remote_tab(local_tab_id)
            .ok_or_else(|| anyhow!("tab {local_tab_id} has no remote mapping"))?;
        inner
            .client
            .set_client_view(codec::SetClientView {
                tab_id: remote_tab_id,
                view,
            })
            .await?;
        Ok(())
    }

    /// Atomically claim the current access/layout lease and install the exact
    /// geometry used for the interaction.
    pub async fn claim_client_viewport(
        &self,
        local_tab_id: TabId,
        viewport: codec::ClientViewport,
    ) -> anyhow::Result<codec::ClientViewportState> {
        let inner = self
            .inner()
            .ok_or_else(|| anyhow!("domain is not attached"))?;
        let remote_tab_id = inner
            .local_to_remote_tab(local_tab_id)
            .ok_or_else(|| anyhow!("tab {local_tab_id} has no remote mapping"))?;
        let viewport = self.translate_client_viewport(viewport)?;
        // As it is sent: see `set_client_viewport`.
        let report = inner
            .reported_viewports
            .lock()
            .unwrap()
            .sent(remote_tab_id, viewport.clone());
        let started_at = Instant::now();
        if mux::geometrytrace::trace_enabled() {
            let summary = Self::viewport_trace(&viewport);
            let geometry = Self::local_tab_geometry_trace(local_tab_id);
            mux::zoom_trace!(
                "gui.viewport.send rpc=claim tab={local_tab_id}/r{remote_tab_id} gen={} \
                 {summary} | {geometry}",
                inner.client.connection_generation()
            );
        }
        let result = inner
            .client
            .claim_client_viewport(codec::ClaimClientViewport {
                tab_id: remote_tab_id,
                viewport,
            })
            .await;
        inner
            .reported_viewports
            .lock()
            .unwrap()
            .replied(remote_tab_id, report, &result);
        mux::zoom_trace!(
            "gui.viewport.ack rpc=claim tab={local_tab_id}/r{remote_tab_id} ok={} elapsed={:?}",
            result.is_ok(),
            started_at.elapsed()
        );
        let state = match result {
            Ok(state) => {
                inner
                    .viewport_latency
                    .lock()
                    .unwrap()
                    .record_success(started_at.elapsed());
                state
            }
            Err(err) => {
                inner
                    .viewport_latency
                    .lock()
                    .unwrap()
                    .record_failure(Instant::now());
                return Err(err);
            }
        };
        self.process_remote_viewport_state(state.clone());
        Ok(state)
    }

    pub async fn set_frontend_access_mode(
        &self,
        local_tab_id: TabId,
        mode: codec::FrontendAccessMode,
        viewport: codec::ClientViewport,
    ) -> anyhow::Result<codec::FrontendAccessState> {
        let inner = self
            .inner()
            .ok_or_else(|| anyhow!("domain is not attached"))?;
        let remote_tab_id = inner
            .local_to_remote_tab(local_tab_id)
            .ok_or_else(|| anyhow!("tab {local_tab_id} has no remote mapping"))?;
        let viewport = self.translate_client_viewport(viewport)?;
        // As it is sent: see `set_client_viewport`.
        let report = inner
            .reported_viewports
            .lock()
            .unwrap()
            .sent(remote_tab_id, viewport.clone());
        let result = inner
            .client
            .set_frontend_access_mode(codec::SetFrontendAccessMode {
                mode,
                tab_id: remote_tab_id,
                viewport,
            })
            .await;
        inner
            .reported_viewports
            .lock()
            .unwrap()
            .replied(remote_tab_id, report, &result);
        let state = result?;
        self.process_remote_access_state(state.clone());
        Ok(state)
    }

    pub fn process_remote_pane_label_change(&self, remote_pane_id: PaneId, label: Option<String>) {
        if let Some(inner) = self.inner() {
            if let Some(local_pane_id) = inner.remote_to_local_pane_id(remote_pane_id) {
                Mux::get().set_pane_label_from_server(local_pane_id, label.as_deref());
            }
        }
    }

    /// What the page of the server's pane `remote_pane_id` says of itself
    /// changed, to `page`: its mirror here says so too.
    pub fn process_remote_page_change(
        &self,
        remote_pane_id: PaneId,
        page: thinkterm_proto::PageSpec,
    ) {
        let Some(inner) = self.inner() else {
            return;
        };
        let Some(local_pane_id) = inner.remote_to_local_pane_id(remote_pane_id) else {
            return;
        };
        let mux = Mux::get();
        let Some(pane) = mux.get_pane(local_pane_id) else {
            return;
        };
        let Some(mirror) = pane.downcast_ref::<ClientPane>() else {
            return;
        };
        // Only a page is changed: a pane is not made one by what is said
        // of a page in its place.
        if !mirror.is_page() {
            return;
        }
        mirror.set_page(Some(page));
        mux.notify(MuxNotification::PageChanged(local_pane_id));
    }

    pub fn process_remote_window_title_change(&self, remote_window_id: WindowId, title: String) {
        if let Some(inner) = self.inner() {
            if let Some(local_window_id) = inner.remote_to_local_window(remote_window_id) {
                if let Some(mut window) = Mux::get().get_window_mut(local_window_id) {
                    window.set_title(&title);
                }
            }
        }
    }

    pub fn process_remote_tab_title_change(&self, remote_tab_id: TabId, title: String) {
        if let Some(inner) = self.inner() {
            if let Some(local_tab_id) = inner.remote_to_local_tab_id(remote_tab_id) {
                if let Some(tab) = Mux::get().get_tab(local_tab_id) {
                    tab.set_title(&title);
                }
            }
        }
    }

    fn process_pane_list(
        inner: Arc<ClientInner>,
        panes: ListPanesResponse,
        mut primary_window_id: Option<WindowId>,
        resend_palette: bool,
        mut replacement: Option<&mut ServerReplacementMirrors>,
    ) -> anyhow::Result<()> {
        let mux = Mux::get();
        // A native/mux window can disappear while an attach or structural RPC
        // is in flight. Never trust mappings retained by the prior resync:
        // remove entries whose local objects no longer exist before using
        // them below.
        inner.expire_stale_mappings();
        log::debug!(
            "domain {}: ListPanes returned {} tabs",
            inner.local_domain_id,
            panes.tabs.len()
        );

        // "Mark" the current set of known remote ids, so that we can "Sweep"
        // any unreferenced ids at the bottom, garbage collection style
        let mut remote_windows_to_forget: HashSet<WindowId> = inner
            .remote_to_local_window
            .lock()
            .unwrap()
            .keys()
            .copied()
            .collect();
        let mut remote_tabs_to_forget: HashSet<WindowId> = inner
            .remote_to_local_tab
            .lock()
            .unwrap()
            .keys()
            .copied()
            .collect();
        let mut remote_panes_to_forget: HashSet<WindowId> = inner
            .remote_to_local_pane
            .lock()
            .unwrap()
            .keys()
            .copied()
            .collect();

        // How many mirror panes the authoritative response actually
        // described. The stale-mirror reap below refuses to act on an
        // empty answer: a half-started server must not condemn the whole
        // session.
        let mut live_mirrors_in_response = 0usize;

        // Where each local window's next tab goes: the wire lists a
        // window's tabs in its order, and a mirror keeps that order.
        let mut placed: HashMap<WindowId, usize> = HashMap::new();
        let pane_pages = &panes.pane_pages;
        for (mut tabroot, tab_title) in panes.tabs.into_iter().zip(panes.tab_titles.iter()) {
            // Sizes off the wire build grids and layouts below. A tab listed
            // with sizes no screen could have is left as it was: not built
            // from, and not swept either, since it has not gone away.
            if !tabroot.is_plausible() {
                log::warn!(
                    "domain {}: ignoring a tab listed with impossible pane sizes",
                    inner.local_domain_id
                );
                if let Some((remote_window_id, remote_tab_id)) = tabroot.window_and_tab_ids() {
                    remote_windows_to_forget.remove(&remote_window_id);
                    remote_tabs_to_forget.remove(&remote_tab_id);
                    // Its mirror stays in the window, so it keeps its place:
                    // the tabs listed after it must not move in ahead of it.
                    if let (Some(window_id), Some(tab_id)) = (
                        inner.remote_to_local_window(remote_window_id),
                        inner.remote_to_local_tab_id(remote_tab_id),
                    ) {
                        place_listed_tab(&mux, &mut placed, window_id, tab_id);
                    }
                }
                for entry in tabroot.entries() {
                    remote_panes_to_forget.remove(&entry.pane_id);
                }
                continue;
            }
            // Translate remote stack ids into stable local ids BEFORE the
            // tree rebuild, so that GUI state keyed by pane_stack_id
            // (collapse layouts, level-2 tab bar scroll) survives resyncs.
            inner.translate_remote_stack_ids(&mut tabroot);

            let root_size = match tabroot.root_size() {
                Some(size) => size,
                None => continue,
            };

            if let Some((remote_window_id, remote_tab_id)) = tabroot.window_and_tab_ids() {
                if inner.tab_is_being_killed(&tabroot) {
                    log::debug!(
                        "domain {}: remote tab {remote_tab_id} is being killed; not mirroring it",
                        inner.local_domain_id
                    );
                    continue;
                }
                let tab;
                // For a tab we already track, the locally-held size (driven
                // by the GUI window geometry) is authoritative; the wire
                // size reflects the server's pane dimensions, which are
                // smaller than the local cells whenever the GUI reserves
                // per-pane chrome (pane nav bar). Adopting the wire size
                // here would shrink the tab by the chrome height on every
                // resync. Only brand-new tabs take the wire size, until a
                // GUI window adopts and resizes them.
                let mut sync_size = root_size;

                remote_windows_to_forget.remove(&remote_window_id);
                remote_tabs_to_forget.remove(&remote_tab_id);

                if let Some(tab_id) = inner.remote_to_local_tab_id(remote_tab_id) {
                    match mux.get_tab(tab_id) {
                        Some(t) => {
                            let local_size = t.get_size();
                            if local_size.rows > 0 && local_size.cols > 0 {
                                sync_size = local_size;
                            }
                            tab = t;
                        }
                        None => {
                            // We likely decided that we hit EOF on the tab and
                            // removed it from the mux.  Let's add it back, but
                            // with a new id.
                            log::trace!(
                                "we had remote_to_local_tab_id mapping of \
                                 {remote_tab_id} -> {tab_id}, but the local \
                                 tab is not in the mux, make a new tab"
                            );
                            inner.remove_old_tab_mapping(remote_tab_id);
                            tab = Arc::new(Tab::new(&root_size));
                            inner.record_remote_to_local_tab_mapping(remote_tab_id, tab.tab_id());
                            mux.add_tab_no_panes(&tab);
                        }
                    };
                } else {
                    tab = Arc::new(Tab::new(&root_size));
                    mux.add_tab_no_panes(&tab);
                    inner.record_remote_to_local_tab_mapping(remote_tab_id, tab.tab_id());
                }

                tab.set_title(tab_title);

                let mut workspace = None;
                // The local window is the geometry authority only while
                // this client holds the tab; a follower draws whatever
                // splits the owner made, which only the wire carries.
                let keep_local_geometry = inner.owns_remote_viewport(remote_tab_id).unwrap_or(true);
                // A follower shows the owner's grid whole (the GUI paints
                // it at the canonical size): the wire root is its size,
                // so the sync is a no-op resize rather than a fresh
                // TabResized per push, and the splits keep their ratios.
                if !keep_local_geometry {
                    sync_size = root_size;
                }
                tab.sync_with_pane_tree_keeping(sync_size, tabroot, keep_local_geometry, |entry| {
                    workspace.replace(entry.workspace.clone());
                    remote_panes_to_forget.remove(&entry.pane_id);
                    live_mirrors_in_response += 1;
                    let pane = if let Some(pane_id) = inner.remote_to_local_pane_id(entry.pane_id) {
                        match mux.get_pane(pane_id) {
                            Some(pane) => {
                                if let Some(client_pane) = pane.downcast_ref::<ClientPane>() {
                                    client_pane.set_remote_tab_id(entry.tab_id);
                                    if resend_palette {
                                        // A reattach can land on a fresh
                                        // server process that never received
                                        // our palette, and its bare defaults
                                        // are what OSC color queries would
                                        // otherwise keep answering. Ordinary
                                        // structural resyncs do not need the
                                        // extra RPC.
                                        client_pane.resend_palette_to_server();
                                        client_pane.reconnect_kitty_frames();
                                    }
                                }
                                pane
                            }
                            None => {
                                // We likely decided that we hit EOF on the tab and
                                // removed it from the mux.  Let's add it back, but
                                // with a new id.
                                inner.remove_old_pane_mapping(entry.pane_id);
                                let pane: Arc<dyn Pane> = Arc::new(ClientPane::new(
                                    &inner,
                                    entry.tab_id,
                                    entry.pane_id,
                                    entry.size,
                                    &entry.title,
                                    entry.alt_screen,
                                ));
                                mux.add_pane(&pane).expect("failed to add pane to mux");
                                pane
                            }
                        }
                    } else {
                        let pane: Arc<dyn Pane> = Arc::new(ClientPane::new(
                            &inner,
                            entry.tab_id,
                            entry.pane_id,
                            entry.size,
                            &entry.title,
                            entry.alt_screen,
                        ));
                        log::debug!(
                            "domain: {} attaching to remote pane {} -> local pane_id {}",
                            inner.local_domain_id,
                            entry.pane_id,
                            pane.pane_id()
                        );
                        mux.add_pane(&pane).expect("failed to add pane to mux");
                        pane
                    };
                    // Whether it holds a plugin's page, the listing says.
                    if let Some(client_pane) = pane.downcast_ref::<ClientPane>() {
                        client_pane.set_page(pane_pages.get(&entry.pane_id).cloned());
                    }
                    pane
                });

                if let Some(local_window_id) = inner.remote_to_local_window(remote_window_id) {
                    log::debug!(
                        "domain: {} adding tab to existing local window {}",
                        inner.local_domain_id,
                        local_window_id
                    );
                    if let Some(window) = mux.get_window(local_window_id) {
                        let needs_add = window.idx_by_id(tab.tab_id()).is_none();
                        drop(window);
                        if needs_add {
                            // Use add_tab_to_window rather than window.push so
                            // that MuxNotification::TabAddedToWindow reaches
                            // the GUI: it relies on that event to impose the
                            // local window geometry on tabs that arrive via
                            // resync (their wire size is the server's, which
                            // sits below the local size by the pane nav bar
                            // reservation).
                            mux.add_tab_to_window(&tab, local_window_id)?;
                        }
                        place_listed_tab(&mux, &mut placed, local_window_id, tab.tab_id());
                        continue;
                    }
                    // The mapping went stale after the initial sweep. Fall
                    // through and adopt/create a live local window instead of
                    // panicking on an asynchronous resync.
                    inner
                        .remote_to_local_window
                        .lock()
                        .unwrap()
                        .remove(&remote_window_id);
                }

                if let (Some(workspace_name), Some(replacements)) =
                    (workspace.as_ref(), replacement.as_deref_mut())
                {
                    if let Some(local_window_id) =
                        replacements.windows_by_workspace.remove(workspace_name)
                    {
                        if mux.get_window(local_window_id).is_some() {
                            log::info!(
                                "rebinding fresh remote window {} into local window {}",
                                remote_window_id,
                                local_window_id
                            );
                            inner.record_remote_to_local_window_mapping(
                                remote_window_id,
                                local_window_id,
                            );
                            mux.add_tab_to_window(&tab, local_window_id)?;
                            place_listed_tab(&mux, &mut placed, local_window_id, tab.tab_id());
                            continue;
                        }
                    }
                }

                if let Some(local_window_id) = primary_window_id {
                    // Adopt the remote window into the local primary window
                    // only when the workspaces agree. Adopting on the
                    // origin-domain claim alone used to grab whichever
                    // remote window the server listed FIRST — typically the
                    // server's own startup window, or another thread's
                    // window — surfacing an unrelated old terminal as a tab
                    // and renaming its workspace on the server, merging it
                    // into the wrong thread for good.
                    let workspace_matches = {
                        let window = mux
                            .get_window(local_window_id)
                            .expect("primary window to be valid");
                        Some(window.get_workspace()) == workspace.as_deref()
                    };
                    if workspace_matches {
                        // Yes! We can use this window
                        log::debug!(
                            "adding remote window {} as tab to local window {}",
                            remote_window_id,
                            local_window_id
                        );
                        inner.record_remote_to_local_window_mapping(
                            remote_window_id,
                            local_window_id,
                        );
                        mux.add_tab_to_window(&tab, local_window_id)?;
                        place_listed_tab(&mux, &mut placed, local_window_id, tab.tab_id());
                        primary_window_id.take();
                        continue;
                    }
                }
                log::info!("making new local window for remote {remote_window_id}");
                let position = None;
                let local_window_id = mux.new_empty_window_for_domain(
                    workspace.take(),
                    position,
                    Some(inner.local_domain_id),
                );
                if let Some(replacement) = replacement.as_deref_mut() {
                    replacement.created_windows.push(*local_window_id);
                }
                inner.record_remote_to_local_window_mapping(remote_window_id, *local_window_id);
                mux.add_tab_to_window(&tab, *local_window_id)?;
                place_listed_tab(&mux, &mut placed, *local_window_id, tab.tab_id());
            }
        }

        for (remote_window_id, window_title) in panes.window_titles {
            if let Some(local_window_id) = inner.remote_to_local_window(remote_window_id) {
                if let Some(mut window) = mux.get_window_mut(local_window_id) {
                    window.set_title(&window_title);
                } else {
                    inner
                        .remote_to_local_window
                        .lock()
                        .unwrap()
                        .remove(&remote_window_id);
                }
            }
        }

        // "Sweep" away our mapping for ids that are no longer present in the
        // latest sync
        log::debug!(
            "after sync, remote_windows_to_forget={remote_windows_to_forget:?}, \
                    remote_tabs_to_forget={remote_tabs_to_forget:?}, \
                    remote_panes_to_forget={remote_panes_to_forget:?}"
        );
        if !remote_windows_to_forget.is_empty() {
            let mut windows = inner.remote_to_local_window.lock().unwrap();
            for w in remote_windows_to_forget {
                windows.remove(&w);
            }
        }
        if !remote_tabs_to_forget.is_empty() {
            let mut tabs = inner.remote_to_local_tab.lock().unwrap();
            for t in remote_tabs_to_forget {
                tabs.remove(&t);
            }
        }
        if !remote_panes_to_forget.is_empty() {
            let mut panes = inner.remote_to_local_pane.lock().unwrap();
            for p in remote_panes_to_forget {
                panes.remove(&p);
            }
        }

        // The sweep above heals the *maps*. It cannot see a mirror that
        // lost its map entries entirely: prepare_server_replacement clears
        // every remote<->local map, so a replacement attempt that failed
        // partway leaves whole tabs with no mapping at all, permanently
        // frozen on their last frame. Identity survives on the panes
        // themselves -- ClientPane records the runtime that allocated its
        // remote id -- so reap every mirror still addressed to a previous
        // mux runtime. When the runtime did not change this collects
        // nothing, so an ordinary reconnect is untouched.
        let committed_server_id = inner.ready_server_id();
        let connected_server_id = inner.client.remote_server_id();
        // Settle the scalar gate before walking the mux: this runs on every
        // resync, and server pushes spawn one per TabResized/TabAddedToWindow.
        let doomed = if committed_server_id.is_some()
            && committed_server_id == connected_server_id
            && live_mirrors_in_response > 0
        {
            stale_mirrors_to_reap(
                mux.iter_panes().into_iter().map(|pane| {
                    let origin = pane
                        .downcast_ref::<ClientPane>()
                        .filter(|_| pane.domain_id() == inner.local_domain_id)
                        .map(|client_pane| {
                            MirrorOrigin::Mirror(
                                client_pane.created_remote_server_id().map(str::to_string),
                            )
                        })
                        .unwrap_or(MirrorOrigin::Foreign);
                    (pane.pane_id(), origin)
                }),
                committed_server_id.as_deref(),
                connected_server_id.as_deref(),
                live_mirrors_in_response,
            )
        } else {
            vec![]
        };
        if !doomed.is_empty() {
            log::info!(
                "domain {}: reaping {} mirror pane(s) {:?} addressed to a replaced \
                 mux runtime (committed runtime {:?})",
                inner.local_domain_id,
                doomed.len(),
                doomed,
                committed_server_id
            );
            {
                // Keep the frontend alive while windows are momentarily
                // empty, exactly like the replacement removal in reattach.
                let _activity = mux::activity::Activity::new();
                for pane_id in &doomed {
                    if let Some(pane) = mux.get_pane(*pane_id) {
                        if let Some(client_pane) = pane.downcast_ref::<ClientPane>() {
                            // Removal calls Pane::kill; the stale remote id
                            // could name an unrelated live pane on the new
                            // server. Discard locally, tell it nothing.
                            client_pane.ignore_next_kill();
                        }
                    }
                    mux.remove_pane(*pane_id);
                }
            }
            mux.prune_dead_windows();
            // The reap can empty a retained recovery window. Left behind,
            // its dead id survives into the next replacement attempt, whose
            // rebind path skips it (`mux.get_window` is None) and mints a
            // brand-new native window instead -- the duplicate this map
            // exists to prevent.
            inner
                .pending_recovery_windows
                .lock()
                .unwrap()
                .retain(|_workspace, window_id| mux.get_window(*window_id).is_some());
        }

        // Each mirror takes the label the server holds, or loses its own:
        // one taken away while this side could not hear of it would stay
        // for good. Set in this sync, so a push handled after it is not
        // undone by it. A label given here that the server has not heard
        // of is told instead.
        let domain = mux.get_domain(inner.local_domain_id);
        let client_domain = domain
            .as_ref()
            .and_then(|domain| domain.downcast_ref::<ClientDomain>());
        let mut unsent = client_domain
            .map(|domain| std::mem::take(&mut *domain.unsent_labels.lock().unwrap()))
            .unwrap_or_default();
        let server_id = inner.client.remote_server_id();
        for pane in mux.iter_panes() {
            if pane.domain_id() != inner.local_domain_id {
                continue;
            }
            let Some(mirror) = pane.downcast_ref::<ClientPane>() else {
                continue;
            };
            let remote_pane_id = mirror.remote_pane_id();
            if !mirror.belongs_to_remote_server(server_id.as_deref())
                || inner.remote_to_local_pane_id(remote_pane_id) != Some(pane.pane_id())
            {
                continue;
            }
            match (client_domain, unsent.remove(&pane.pane_id())) {
                // Shown again, as the server telling back an earlier one
                // may have landed over it, and told under a new number: a
                // telling of it failing late on the old connection is not
                // to keep it again.
                (Some(client_domain), Some(label)) => {
                    mux.set_pane_label_from_server(pane.pane_id(), label.as_deref());
                    let number = client_domain
                        .label_edits
                        .lock()
                        .unwrap()
                        .number(pane.pane_id());
                    send_label(
                        Arc::clone(&inner),
                        pane.pane_id(),
                        remote_pane_id,
                        label,
                        number,
                    );
                }
                _ => {
                    mux.set_pane_label_from_server(
                        pane.pane_id(),
                        panes.pane_labels.get(&remote_pane_id).map(String::as_str),
                    );
                }
            }
        }

        Ok(())
    }

    fn finish_attach(
        domain_id: DomainId,
        client: Client,
        panes: ListPanesResponse,
        primary_window_id: Option<WindowId>,
    ) -> anyhow::Result<()> {
        let mux = Mux::get();
        let domain = mux
            .get_domain(domain_id)
            .ok_or_else(|| anyhow!("invalid domain id {}", domain_id))?;
        let domain = domain
            .downcast_ref::<Self>()
            .ok_or_else(|| anyhow!("domain {} is not a ClientDomain", domain_id))?;
        let threshold = domain.config.local_echo_threshold_ms();
        let overlay_lag_indicator = domain.config.overlay_lag_indicator();

        // The server behind this attach may be a new process: its image
        // generations start over, and a copy kept from the old one would
        // pass for current.
        crate::pane::forget_images_for_domain(domain_id);
        let inner = Arc::new(ClientInner::new(
            domain_id,
            client,
            threshold,
            overlay_lag_indicator,
        ));
        {
            let ssh = domain.ssh.lock().unwrap();
            let mut guard = domain.inner.lock().unwrap();
            if guard.is_some() {
                // A concurrent attach already installed an inner. Replacing
                // it would orphan every existing local window/pane while the
                // fresh (empty) remote<->local maps re-materialize duplicates
                // of all remote windows.
                log::warn!(
                    "domain {domain_id} is already attached; dropping duplicate attach result"
                );
                return Ok(());
            }
            inner.client.mark_attached()?;
            if let Some(ssh) = ssh.as_ref() {
                // Host preferences may have changed during the handshake.
                inner.client.set_quic(ssh.domain.quic);
                inner.client.set_stored_passwords(ssh.passwords.clone());
            }
            guard.replace(Arc::clone(&inner));
        }

        if let Err(err) =
            Self::process_pane_list(Arc::clone(&inner), panes, primary_window_id, false, None)
        {
            inner.client.close();
            domain.perform_detach();
            return Err(err);
        }

        // What the server said about the lease before there was an inner
        // to hold it: applied now that the tabs it names exist here.
        let early = std::mem::take(&mut *domain.early_remote_state.lock().unwrap());
        if early.generation != inner.client.connection_generation() {
            return Ok(());
        }
        if let Some(access) = early.access {
            domain.process_remote_access_state(access);
        }
        for viewport in early.viewports {
            domain.process_remote_viewport_state(viewport);
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        accepts_generation, acknowledge_recovery_target, active_remote_tabs_by_workspace,
        attach_failure, attach_with_retry_loop, consistent_remote_tab_id, is_fatal_attach_error,
        next_attach_backoff, owns_remote_viewport_from_states, place_in_listed_order,
        remote_frontend_gate_from_state, remote_move_pane_id, server_runtime_replaced,
        stale_mirrors_to_reap, thread_id_for_workspace, AttachAttemptOutcome, AttachProgress,
        AttachRetryOutcome, AttachRetryTiming, AutomaticRemotePaneResize, FrontendRecoveryAck,
        FrontendRecoveryBarrier,
        FrontendRecoverySlot, LabelEdits, MirrorOrigin, RemoteFrontendGate, ResyncCoordinatorState,
        ResyncDriverAction, ResyncOutcome, ResyncRequestKind, SharedResyncCompletion,
        ViewportLatencyState,
    };
    use crate::client::ClientConnectionPhase;
    use mux::connui::ConnectionUI;
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::rc::Rc;
    use std::time::{Duration, Instant};

    fn client_id(hostname: &str, id: usize) -> mux::client::ClientId {
        mux::client::ClientId {
            hostname: hostname.to_string(),
            username: "test-user".to_string(),
            pid: 42,
            epoch: 123,
            id,
            ssh_auth_sock: None,
        }
    }

    fn fast_retry_timing() -> AttachRetryTiming {
        AttachRetryTiming {
            initial_backoff: Duration::from_millis(1),
            max_backoff: Duration::from_millis(2),
            cancellation_poll: Duration::from_millis(1),
        }
    }

    fn start_resync_generation(state: &mut ResyncCoordinatorState, now: Instant) -> u64 {
        match state.next_action(now) {
            ResyncDriverAction::Run(generation) => generation,
            ResyncDriverAction::Stop => panic!("expected a queued resync, got stop"),
            ResyncDriverAction::Wait { .. } => panic!("expected an immediate resync, got timer"),
        }
    }

    fn finish_resync_generation(
        state: &mut ResyncCoordinatorState,
        generation: u64,
        outcome: ResyncOutcome,
        now: Instant,
    ) {
        state.finish(
            generation,
            Ok(SharedResyncCompletion {
                generation,
                outcome,
            }),
            now,
        );
    }

    #[test]
    fn remote_panes_receive_only_explicit_environment_settings() {
        use super::{ClientDomain, ClientDomainConfig};
        use mux::command_spec::CommandSpecExt;
        use portable_pty::CommandBuilder;

        let _ = promise::spawn::SimpleExecutor::new();
        mux::Mux::set_mux(&std::sync::Arc::new(mux::Mux::new(None)));
        let mut cmd = CommandBuilder::new("prog");
        cmd.base_env("PATH", "only-on-the-sender");
        cmd.base_env("THINKTERM_TEST_SENDER_ONLY", "private");
        cmd.env("EXPLICIT", "chosen");
        cmd.env(mux::program_resume::TOKEN_ENV, "not-for-the-child");
        cmd.set_require_cwd(true);
        let local = ClientDomain::new(ClientDomainConfig::Unix(Default::default()));
        let local = local
            .command_spec_for(Some(&cmd))
            .unwrap()
            .into_command_builder();
        assert_eq!(local.get_env("THINKTERM_TEST_SENDER_ONLY").unwrap(), "private");

        let proxy = config::UnixDomain {
            proxy_command: Some(vec!["proxy".into()]),
            ..Default::default()
        };
        for config in [
            ClientDomainConfig::Ssh(Default::default()),
            ClientDomainConfig::Tls(Default::default()),
            ClientDomainConfig::Unix(proxy),
        ] {
            let domain = ClientDomain::new(config);
            assert!(domain.command_spec_for(None).is_none());
            let sent = domain.command_spec_for(Some(&local)).unwrap();
            assert_eq!(sent.env.len(), 2);
            assert_eq!(sent.env[0], thinkterm_proto::EnvVar::HOST_BASE);
            assert_eq!(sent.env[1].key, b"EXPLICIT");
            let child = sent.into_command_builder();
            assert!(child.get_env("THINKTERM_TEST_SENDER_ONLY").is_none());
            assert!(child.get_env(mux::program_resume::TOKEN_ENV).is_none());
            assert!(child.get_env("PATH") == CommandBuilder::new("prog").get_env("PATH"));
            assert_eq!(child.get_env("EXPLICIT").unwrap(), "chosen");
            assert!(child.get_require_cwd());
        }
    }

    #[test]
    fn passwords_for_a_new_way_there_reach_only_the_next_attach() {
        // `ClientDomain::new` subscribes to the process-wide Mux.
        let _ = promise::spawn::SimpleExecutor::new();
        mux::Mux::set_mux(&std::sync::Arc::new(mux::Mux::new(None)));
        let old_way = config::SshDomain {
            name: "inside".to_string(),
            remote_address: "inside.invalid".to_string(),
            jump_hosts: vec![config::SshJumpHost {
                remote_address: "old-jump.invalid".to_string(),
                stored_password: Some("old jump secret".to_string()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let domain = super::ClientDomain::new(super::ClientDomainConfig::Ssh(old_way.clone()));

        // While connected, the host is given another jump host, and then
        // that one a password.
        let mut new_way = old_way.clone();
        new_way.jump_hosts[0] = config::SshJumpHost {
            remote_address: "new-jump.invalid".to_string(),
            ..Default::default()
        };
        domain.set_ssh_config_for_next_attach(new_way.clone());
        let mut with_password = new_way;
        with_password.jump_hosts[0].stored_password = Some("new jump secret".to_string());
        domain.set_stored_passwords(mux::ssh::StoredPasswords::of(&with_password));

        // A session still going the old way is given nothing of it...
        let mut live = mux::ssh::StoredPasswords::of(&old_way);
        let new_passwords = domain.ssh_connection_config().unwrap().passwords;
        assert!(!live.replace_if_same_way(new_passwords));
        // ...and the next attach goes the new way, with that password.
        let next = domain.ssh_domain_config().unwrap();
        assert_eq!(next.jump_hosts[0].remote_address, "new-jump.invalid");
        assert_eq!(
            next.jump_hosts[0].stored_password.as_deref(),
            Some("new jump secret")
        );

        // Attached the new way, the session that is on is given what is
        // kept for that way from then on.
        let mut reattached = domain.ssh_connection_config().unwrap().passwords;
        with_password.jump_hosts[0].stored_password = Some("newer jump secret".to_string());
        let newer = mux::ssh::StoredPasswords::of(&with_password);
        assert!(reattached.replace_if_same_way(newer.clone()));
        domain.set_stored_passwords(newer);
        assert_eq!(
            domain.ssh_domain_config().unwrap().jump_hosts[0]
                .stored_password
                .as_deref(),
            Some("newer jump secret")
        );
    }

    #[test]
    fn a_password_for_a_host_moved_under_the_same_name_stays_off_the_old_session() {
        let _ = promise::spawn::SimpleExecutor::new();
        mux::Mux::set_mux(&std::sync::Arc::new(mux::Mux::new(None)));
        let old_host = config::SshDomain {
            name: "same label".to_string(),
            remote_address: "old.invalid".to_string(),
            ..Default::default()
        };
        let domain = super::ClientDomain::new(super::ClientDomainConfig::Ssh(old_host.clone()));
        let mut live = domain.ssh_connection_config().unwrap().passwords;

        // Reached directly, at another address now, under the same name.
        let mut new_host = old_host;
        new_host.remote_address = "new.invalid".to_string();
        domain.set_ssh_config_for_next_attach(new_host.clone());
        new_host.stored_password = Some("new host secret".to_string());
        let passwords = mux::ssh::StoredPasswords::of(&new_host);
        assert!(!live.replace_if_same_way(passwords.clone()));
        domain.set_stored_passwords(passwords);
        let next = domain.ssh_domain_config().unwrap();
        assert_eq!(next.remote_address, "new.invalid");
        assert_eq!(next.stored_password.as_deref(), Some("new host secret"));
    }

    #[test]
    fn attach_retries_keep_the_binding_until_a_new_password_is_supplied() {
        let _ = promise::spawn::SimpleExecutor::new();
        mux::Mux::set_mux(&std::sync::Arc::new(mux::Mux::new(None)));
        let domain = super::ClientDomain::new(super::ClientDomainConfig::Ssh(config::SshDomain {
            remote_address: "private.invalid".into(),
            stored_password: Some("original".into()),
            ..Default::default()
        }));
        let initial = domain.ssh_connection_config().unwrap();
        assert_eq!(
            initial.resolve_attempt().unwrap().1.for_prompt(None),
            Some("original")
        );

        // The next resolution of the same alias gains a bastion during backoff.
        domain
            .ssh
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .domain
            .ssh_option
            .insert("proxyjump".into(), "other-relay.invalid".into());
        let retry = domain.ssh_connection_config().unwrap();
        assert_eq!(retry.passwords, initial.passwords);
        assert_eq!(retry.resolve_attempt().unwrap().1.for_prompt(None), None);

        let mut edited = retry.domain;
        edited.stored_password = Some("replacement".into());
        domain.set_stored_passwords(mux::ssh::StoredPasswords::of(&edited));
        let updated = domain.ssh_connection_config().unwrap();
        assert_eq!(
            updated.resolve_attempt().unwrap().1.for_prompt(None),
            Some("replacement")
        );
        assert!(!initial.passwords.same_way(&updated.passwords));
    }

    #[test]
    fn a_tab_listed_with_impossible_sizes_keeps_its_place() {
        // Window methods notify the process-wide Mux; nothing else here uses it.
        let _ = promise::spawn::SimpleExecutor::new();
        mux::Mux::set_mux(&std::sync::Arc::new(mux::Mux::new(None)));
        let size = wezterm_term::TerminalSize::default();
        let tabs: Vec<_> = (0..3)
            .map(|_| std::sync::Arc::new(mux::tab::Tab::new(&size)))
            .collect();
        let ids: Vec<_> = tabs.iter().map(|tab| tab.tab_id()).collect();
        let mut window = mux::window::Window::new(None, None, None);
        for tab in &tabs {
            window.push(tab);
        }
        let order = |window: &mux::window::Window| {
            window.iter().map(|tab| tab.tab_id()).collect::<Vec<_>>()
        };

        // Listed A, X, B with X's sizes impossible: X is not rebuilt, but its
        // mirror still takes its turn, so B does not move in ahead of it.
        let mut slot = 0;
        for id in [ids[0], ids[1], ids[2]] {
            place_in_listed_order(&mut window, &mut slot, id);
        }
        assert_eq!(order(&window), [ids[0], ids[1], ids[2]]);

        // Listed in another order, the window follows; a tab it does not hold
        // takes no place.
        let elsewhere = mux::tab::Tab::new(&size).tab_id();
        let mut slot = 0;
        for id in [ids[2], elsewhere, ids[0], ids[1]] {
            place_in_listed_order(&mut window, &mut slot, id);
        }
        assert_eq!(slot, 3);
        assert_eq!(order(&window), [ids[2], ids[0], ids[1]]);
    }

    #[test]
    fn resync_single_flight_fans_one_completion_out_to_all_joiners() {
        let now = Instant::now();
        let mut state = ResyncCoordinatorState::default();
        let (leader, start_driver, _) = state.request(ResyncRequestKind::Immediate, now);
        assert!(start_driver);
        assert!(!leader.joined_existing);
        let generation = start_resync_generation(&mut state, now);

        let mut joiners = Vec::new();
        for _ in 0..100 {
            let (ticket, start_driver, wake) = state.request(ResyncRequestKind::Immediate, now);
            assert!(!start_driver);
            assert!(wake.is_none());
            assert!(ticket.joined_existing);
            joiners.push(ticket);
        }

        finish_resync_generation(&mut state, generation, ResyncOutcome::Applied, now);
        let leader_completion = smol::block_on(leader.receiver)
            .expect("leader sender remains live")
            .expect("resync succeeds");
        assert_eq!(leader_completion.generation, generation);
        for ticket in joiners {
            let completion = smol::block_on(ticket.receiver)
                .expect("joiner sender remains live")
                .expect("joined resync succeeds");
            assert_eq!(completion, leader_completion);
        }
    }

    #[test]
    fn missing_mapping_after_a_join_coalesces_one_fresh_generation() {
        let now = Instant::now();
        let mut state = ResyncCoordinatorState::default();
        let (_leader, _, _) = state.request(ResyncRequestKind::Immediate, now);
        let first = start_resync_generation(&mut state, now);
        let (joined, _, _) = state.request(ResyncRequestKind::Immediate, now);
        assert!(joined.joined_existing);
        finish_resync_generation(&mut state, first, ResyncOutcome::Applied, now);
        let joined_completion = smol::block_on(joined.receiver)
            .expect("joined sender remains live")
            .expect("first resync succeeds");

        let mut trailing = Vec::new();
        for _ in 0..100 {
            let (ticket, _, _) = state.request(
                ResyncRequestKind::FreshAfter(joined_completion.generation),
                now,
            );
            trailing.push(ticket);
        }
        let second = start_resync_generation(&mut state, now);
        assert_eq!(second, first + 1);
        finish_resync_generation(&mut state, second, ResyncOutcome::Applied, now);
        for ticket in trailing {
            let completion = smol::block_on(ticket.receiver)
                .expect("trailing sender remains live")
                .expect("trailing resync succeeds");
            assert_eq!(completion.generation, second);
        }
    }

    #[test]
    fn background_burst_waits_for_the_active_resync_and_runs_once() {
        let started = Instant::now();
        let mut state = ResyncCoordinatorState::default();
        let (_leader, _, _) = state.request(ResyncRequestKind::Immediate, started);
        let first = start_resync_generation(&mut state, started);
        let mut background = Vec::new();
        for _ in 0..20 {
            let (ticket, _, _) = state.request(
                ResyncRequestKind::Background,
                started + Duration::from_millis(100),
            );
            background.push(ticket);
        }
        assert_eq!(
            state.queued.map(|queued| queued.generation),
            Some(first + 1)
        );

        let completed = started + Duration::from_millis(800);
        finish_resync_generation(&mut state, first, ResyncOutcome::Applied, completed);
        let trailing = start_resync_generation(&mut state, completed);
        assert_eq!(trailing, first + 1);
        finish_resync_generation(&mut state, trailing, ResyncOutcome::Applied, completed);
        for ticket in background {
            let completion = smol::block_on(ticket.receiver)
                .expect("background sender remains live")
                .expect("trailing resync succeeds");
            assert_eq!(completion.generation, trailing);
        }
    }

    #[test]
    fn immediate_resync_wakes_and_upgrades_a_background_timer() {
        let started = Instant::now();
        let mut state = ResyncCoordinatorState::default();
        state.last_started_at = Some(started);
        let (_background, start_driver, _) = state.request(
            ResyncRequestKind::Background,
            started + Duration::from_millis(100),
        );
        assert!(start_driver);
        let wake_receiver = match state.next_action(started + Duration::from_millis(100)) {
            ResyncDriverAction::Wait { delay, wake } => {
                assert_eq!(delay, Duration::from_millis(400));
                wake
            }
            _ => panic!("background request should wait for its gap"),
        };

        let (immediate, _, wake) = state.request(
            ResyncRequestKind::Immediate,
            started + Duration::from_millis(110),
        );
        assert!(!immediate.joined_existing);
        wake.expect("the active timer is interruptible")
            .send(())
            .expect("driver still holds its receiver");
        smol::block_on(wake_receiver).expect("timer wake is delivered");
        assert!(matches!(
            state.next_action(started + Duration::from_millis(110)),
            ResyncDriverAction::Run(_)
        ));
    }

    #[test]
    fn resync_failure_releases_the_gap_and_deferred_stops_trailing_work() {
        let now = Instant::now();
        let mut failed = ResyncCoordinatorState::default();
        let (leader, _, _) = failed.request(ResyncRequestKind::Immediate, now);
        let first = start_resync_generation(&mut failed, now);
        let (joiner, _, _) = failed.request(ResyncRequestKind::Immediate, now);
        let (trailing, _, _) = failed.request(ResyncRequestKind::Background, now);
        let shared_error = std::sync::Arc::from("list panes failed");
        failed.finish(first, Err(std::sync::Arc::clone(&shared_error)), now);
        let leader_error = smol::block_on(leader.receiver)
            .expect("leader receives the failure")
            .expect_err("leader sees the RPC failure");
        let joiner_error = smol::block_on(joiner.receiver)
            .expect("joiner receives the failure")
            .expect_err("joiner sees the RPC failure");
        assert!(std::sync::Arc::ptr_eq(&leader_error, &shared_error));
        assert!(std::sync::Arc::ptr_eq(&joiner_error, &shared_error));
        assert_eq!(start_resync_generation(&mut failed, now), first + 1);
        finish_resync_generation(&mut failed, first + 1, ResyncOutcome::Applied, now);
        assert!(smol::block_on(trailing.receiver)
            .expect("trailing sender remains live")
            .is_ok());

        let mut deferred = ResyncCoordinatorState::default();
        let (leader, _, _) = deferred.request(ResyncRequestKind::Immediate, now);
        let first = start_resync_generation(&mut deferred, now);
        let (trailing, _, _) = deferred.request(ResyncRequestKind::Background, now);
        finish_resync_generation(&mut deferred, first, ResyncOutcome::Deferred, now);
        assert_eq!(
            smol::block_on(leader.receiver)
                .expect("leader sender remains live")
                .expect("defer is not an RPC error")
                .outcome,
            ResyncOutcome::Deferred
        );
        assert_eq!(
            smol::block_on(trailing.receiver)
                .expect("trailing sender is completed")
                .expect("defer is not an RPC error")
                .outcome,
            ResyncOutcome::Deferred
        );
        assert!(matches!(
            deferred.next_action(now),
            ResyncDriverAction::Stop
        ));
    }

    #[test]
    fn mutation_catchup_survives_a_deferred_active_generation() {
        let now = Instant::now();
        let mut state = ResyncCoordinatorState::default();
        let (leader, _, _) = state.request(ResyncRequestKind::Immediate, now);
        let first = start_resync_generation(&mut state, now);

        // The last mutation guard can drop after resync_once has decided to
        // defer but before the coordinator records that completion.
        let (catchup, _, _) = state.request(ResyncRequestKind::MutationCatchup, now);
        finish_resync_generation(&mut state, first, ResyncOutcome::Deferred, now);
        assert_eq!(
            smol::block_on(leader.receiver)
                .expect("leader sender remains live")
                .expect("defer is not an RPC error")
                .outcome,
            ResyncOutcome::Deferred
        );

        let second = start_resync_generation(&mut state, now);
        assert_eq!(second, first + 1);
        finish_resync_generation(&mut state, second, ResyncOutcome::Applied, now);
        assert_eq!(
            smol::block_on(catchup.receiver)
                .expect("catchup sender remains live")
                .expect("catchup resync succeeds")
                .generation,
            second
        );
    }

    #[test]
    fn attach_backoff_doubles_and_caps() {
        let maximum = Duration::from_secs(10);
        let mut delay = Duration::from_secs(1);
        let mut observed = vec![delay];
        for _ in 0..5 {
            delay = next_attach_backoff(delay, maximum);
            observed.push(delay);
        }
        assert_eq!(
            observed,
            vec![
                Duration::from_secs(1),
                Duration::from_secs(2),
                Duration::from_secs(4),
                Duration::from_secs(8),
                Duration::from_secs(10),
                Duration::from_secs(10),
            ]
        );
    }

    #[test]
    fn transient_attach_failures_retry_until_success() {
        let attempts = Rc::new(Cell::new(0));
        let attempt_counter = Rc::clone(&attempts);
        let outcome = smol::block_on(attach_with_retry_loop(
            "retry-test",
            ConnectionUI::new_headless(),
            move || {
                let attempt = attempt_counter.get() + 1;
                attempt_counter.set(attempt);
                async move {
                    if attempt < 3 {
                        Err(anyhow::anyhow!("temporary routing failure"))
                    } else {
                        Ok(AttachAttemptOutcome::AttachedHere)
                    }
                }
            },
            || true,
            None,
            None,
            &AttachProgress::default(),
            fast_retry_timing(),
        ))
        .expect("transient failures should eventually attach");
        assert_eq!(outcome, AttachRetryOutcome::Attached);
        assert_eq!(attempts.get(), 3);
    }

    #[test]
    fn attempt_budget_stops_after_the_last_attempt() {
        let attempts = Rc::new(Cell::new(0));
        let attempt_counter = Rc::clone(&attempts);
        let progress = Rc::new(AttachProgress::default());
        let attempt_progress = Rc::clone(&progress);
        let last_seen = Rc::new(Cell::new(None));
        let seen_at_attempt = Rc::clone(&last_seen);

        let err = smol::block_on(attach_with_retry_loop(
            "attempt-budget-test",
            ConnectionUI::new_headless(),
            move || {
                attempt_counter.set(attempt_counter.get() + 1);
                seen_at_attempt.set(attempt_progress.current());
                async { Err(anyhow::anyhow!("still unavailable")) }
            },
            || true,
            None,
            Some(3),
            &progress,
            fast_retry_timing(),
        ))
        .expect_err("the attempt budget must return the last error");

        assert!(err.to_string().contains("still unavailable"));
        assert_eq!(attempts.get(), 3);
        assert_eq!(last_seen.get(), Some((3, 3)));
    }

    #[test]
    fn abandoning_the_ui_after_our_attach_asks_the_caller_to_detach() {
        let checks = Rc::new(Cell::new(0));
        let keep_checks = Rc::clone(&checks);
        let outcome = smol::block_on(attach_with_retry_loop(
            "abandoned-after-attach",
            ConnectionUI::new_headless(),
            || async { Ok(AttachAttemptOutcome::AttachedHere) },
            move || {
                let check = keep_checks.get();
                keep_checks.set(check + 1);
                check == 0
            },
            None,
            Some(3),
            &AttachProgress::default(),
            fast_retry_timing(),
        ))
        .expect("abandonment is not an attach error");
        assert_eq!(outcome, AttachRetryOutcome::AbandonedAfterAttach);
        assert_eq!(checks.get(), 2);
    }

    #[test]
    fn abandoning_the_ui_after_someone_elses_attach_leaves_it_alone() {
        let outcome = smol::block_on(attach_with_retry_loop(
            "already-attached",
            ConnectionUI::new_headless(),
            || async { Ok(AttachAttemptOutcome::AlreadyAttached) },
            {
                let checks = Rc::new(Cell::new(0));
                move || {
                    let check = checks.get();
                    checks.set(check + 1);
                    check == 0
                }
            },
            None,
            Some(3),
            &AttachProgress::default(),
            fast_retry_timing(),
        ))
        .expect("abandonment is not an attach error");
        assert_eq!(outcome, AttachRetryOutcome::Cancelled);
    }

    #[test]
    fn cancellation_stops_before_a_second_attempt() {
        let attempts = Rc::new(Cell::new(0));
        let attempt_counter = Rc::clone(&attempts);
        let keep_checks = Rc::new(Cell::new(0));
        let keep_counter = Rc::clone(&keep_checks);
        let outcome = smol::block_on(attach_with_retry_loop(
            "cancel-test",
            ConnectionUI::new_headless(),
            move || {
                attempt_counter.set(attempt_counter.get() + 1);
                async { Err(anyhow::anyhow!("temporary routing failure")) }
            },
            move || {
                let check = keep_counter.get();
                keep_counter.set(check + 1);
                check == 0
            },
            None,
            None,
            &AttachProgress::default(),
            fast_retry_timing(),
        ))
        .expect("cancellation is not an attach error");
        assert_eq!(outcome, AttachRetryOutcome::Cancelled);
        assert_eq!(attempts.get(), 1);
    }

    #[test]
    fn retry_budget_stops_after_the_current_failure() {
        let attempts = Rc::new(Cell::new(0));
        let attempt_counter = Rc::clone(&attempts);
        let err = smol::block_on(attach_with_retry_loop(
            "budget-test",
            ConnectionUI::new_headless(),
            move || {
                attempt_counter.set(attempt_counter.get() + 1);
                async { Err(anyhow::anyhow!("still unavailable")) }
            },
            || true,
            Some(Duration::ZERO),
            None,
            &AttachProgress::default(),
            fast_retry_timing(),
        ))
        .expect_err("an exhausted retry budget returns the last error");
        assert!(err.to_string().contains("still unavailable"));
        assert_eq!(attempts.get(), 1);
    }

    #[test]
    fn fatal_attach_errors_do_not_retry_even_when_wrapped() {
        let fatal_errors = [
            anyhow::Error::new(mux::ssh::AuthCancelledError).context("ssh setup"),
            anyhow::Error::new(mux::ssh::StoredPasswordRefused(
                "password auth status: Denied".to_string(),
            ))
            .context("ssh setup"),
            anyhow::Error::new(crate::client::IncompatibleVersionError {
                version: "20990101-000000-abcdef".to_string(),
                codec_vers: 1,
            })
            .context("version check"),
            anyhow::Error::new(wezterm_ssh::HostVerificationFailed {
                remote_address: "example.test:22".to_string(),
                key: "SHA256:test".to_string(),
                file: None,
                jump: None,
                review: None,
            })
            .context("host verification"),
            anyhow::Error::new(crate::client::RemoteMuxMissing {
                host: "server-a:22".to_string(),
            })
            .context("Installing ThinkTerm failed: cancelled"),
            anyhow::Error::new(crate::client::RemoteInstallDeclined {
                host: "server-a:22".to_string(),
            }),
            anyhow::Error::new(crate::client::RemoteMuxNotFound {
                host: "server-a:22".to_string(),
            }),
            anyhow::Error::new(crate::client::RemoteMuxNotRunning {
                host: "server-a:22".to_string(),
            })
            .context("Checking server version"),
        ];
        for err in fatal_errors {
            assert!(is_fatal_attach_error(&err), "{}", format!("{err:#}"));
            // The log has a word of its own for each, and no name of a host.
            assert_ne!(attach_failure(&err), "connection failed", "{err:#}");
        }
        let other = anyhow::anyhow!("server-a:22 refused").context("server-a:22");
        assert_eq!(attach_failure(&other), "connection failed");
    }

    #[test]
    fn retry_loop_stops_after_one_fatal_attempt() {
        let attempts = Rc::new(Cell::new(0));
        let attempt_counter = Rc::clone(&attempts);
        let err = smol::block_on(attach_with_retry_loop(
            "fatal-test",
            ConnectionUI::new_headless(),
            move || {
                attempt_counter.set(attempt_counter.get() + 1);
                async { Err(anyhow::Error::new(mux::ssh::AuthCancelledError)) }
            },
            || true,
            None,
            None,
            &AttachProgress::default(),
            fast_retry_timing(),
        ))
        .expect_err("fatal failures must be returned immediately");
        assert!(is_fatal_attach_error(&err));
        assert_eq!(attempts.get(), 1);
    }

    #[test]
    fn routing_and_stalled_handshake_errors_remain_transient() {
        let stalled =
            anyhow::Error::new(crate::client::VersionHandshakeStalled { timeout_secs: 60 })
                .context("Checking server version");
        assert!(!is_fatal_attach_error(&stalled));
        assert_eq!(attach_failure(&stalled), "request timed out");
        assert!(!is_fatal_attach_error(&anyhow::anyhow!(
            "Connection failed: No route to host (os error 65)"
        )));
    }

    fn access(
        mode: codec::FrontendAccessMode,
        owner: Option<mux::client::ClientId>,
        generation: u64,
    ) -> codec::FrontendAccessState {
        codec::FrontendAccessState {
            mode,
            owner,
            generation,
        }
    }

    fn viewport(
        tab_id: mux::tab::TabId,
        owner: Option<mux::client::ClientId>,
        access: codec::FrontendAccessState,
    ) -> codec::ClientViewportState {
        codec::ClientViewportState {
            tab_id,
            owner,
            canonical_size: wezterm_term::TerminalSize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
                dpi: 96,
            },
            view: None,
            generation: 1,
            access,
        }
    }

    #[test]
    fn equal_or_older_frontend_generations_are_ignored() {
        assert!(accepts_generation(None, 0));
        assert!(accepts_generation(Some(9), 10));
        assert!(!accepts_generation(Some(9), 9));
        assert!(!accepts_generation(Some(9), 8));
    }

    #[test]
    fn automatic_remote_resize_uses_samples_and_hysteresis() {
        let now = Instant::now();
        let mut state = ViewportLatencyState::default();
        assert_eq!(
            state.choose(now, true, false),
            AutomaticRemotePaneResize::Live
        );

        for _ in 0..3 {
            state.record_success(Duration::from_millis(50));
        }
        assert_eq!(
            state.choose(now, true, false),
            AutomaticRemotePaneResize::Live
        );

        state.record_success(Duration::from_millis(500));
        assert_eq!(
            state.choose(now, true, false),
            AutomaticRemotePaneResize::OnRelease
        );

        // The 80-140ms band retains the previous decision instead of
        // oscillating at a threshold while the connection jitters.
        state.ewma_ms = Some(110.0);
        assert_eq!(
            state.choose(now, true, false),
            AutomaticRemotePaneResize::OnRelease
        );
        state.ewma_ms = Some(70.0);
        assert_eq!(
            state.choose(now, true, false),
            AutomaticRemotePaneResize::Live
        );
    }

    #[test]
    fn automatic_remote_resize_degrades_for_failure_tardy_and_reconnect() {
        let now = Instant::now();
        let mut state = ViewportLatencyState::default();
        for _ in 0..3 {
            state.record_success(Duration::from_millis(40));
        }
        state.record_failure(now);
        assert_eq!(
            state.choose(now, true, false),
            AutomaticRemotePaneResize::OnRelease
        );

        state.degraded_until = Some(now - Duration::from_millis(1));
        state.ewma_ms = Some(40.0);
        assert_eq!(
            state.choose(now, true, false),
            AutomaticRemotePaneResize::Live
        );
        assert_eq!(
            state.choose(now, true, true),
            AutomaticRemotePaneResize::OnRelease
        );
        assert_eq!(
            state.choose(now, false, false),
            AutomaticRemotePaneResize::OnRelease
        );
    }

    #[test]
    fn handoff_ownership_uses_latest_connection_state_across_tabs() {
        let mac = client_id("mac", 1);
        let vm = client_id("vm", 2);
        let stale_tab = viewport(
            7,
            Some(mac.clone()),
            access(codec::FrontendAccessMode::Handoff, Some(mac.clone()), 1),
        );

        // The VM claimed globally while another tab was active.  This tab's
        // viewport snapshot is stale, but it must immediately become blocked.
        let vm_owns = access(codec::FrontendAccessMode::Handoff, Some(vm.clone()), 2);
        assert_eq!(
            owns_remote_viewport_from_states(&mac, Some(&vm_owns), Some(&stale_tab)),
            Some(false)
        );

        // After the Mac claims its currently selected tab, it must immediately
        // use its full local size even before that tab receives another lease
        // publication.
        let mac_owns = access(codec::FrontendAccessMode::Handoff, Some(mac.clone()), 3);
        assert_eq!(
            owns_remote_viewport_from_states(&mac, Some(&mac_owns), Some(&stale_tab)),
            Some(true)
        );
        assert_eq!(
            owns_remote_viewport_from_states(&mac, Some(&mac_owns), None),
            Some(true)
        );
    }

    #[test]
    fn collaborative_ownership_remains_per_tab() {
        let mac = client_id("mac", 1);
        let vm = client_id("vm", 2);
        let shared = access(codec::FrontendAccessMode::TmuxLatest, Some(vm.clone()), 4);
        let mac_tab = viewport(7, Some(mac.clone()), shared.clone());
        let vm_tab = viewport(8, Some(vm), shared.clone());

        assert_eq!(
            owns_remote_viewport_from_states(&mac, Some(&shared), Some(&mac_tab)),
            Some(true)
        );
        assert_eq!(
            owns_remote_viewport_from_states(&mac, Some(&shared), Some(&vm_tab)),
            Some(false)
        );
    }

    #[test]
    fn frontend_gate_separates_connection_health_from_handoff_ownership() {
        let mac = client_id("mac", 1);
        let vm = client_id("vm", 2);
        let mac_owns = access(codec::FrontendAccessMode::Handoff, Some(mac.clone()), 1);
        let vm_owns = access(codec::FrontendAccessMode::Handoff, Some(vm.clone()), 2);
        let unowned = access(codec::FrontendAccessMode::Handoff, None, 3);
        let shared = access(codec::FrontendAccessMode::TmuxLatest, Some(vm), 4);

        assert_eq!(
            remote_frontend_gate_from_state(ClientConnectionPhase::Ready, Some(&mac_owns), &mac,),
            RemoteFrontendGate::Visible
        );
        assert_eq!(
            remote_frontend_gate_from_state(ClientConnectionPhase::Ready, Some(&vm_owns), &mac,),
            RemoteFrontendGate::Claimable {
                owner: vm_owns.owner.clone(),
            }
        );
        assert_eq!(
            remote_frontend_gate_from_state(ClientConnectionPhase::Ready, Some(&unowned), &mac,),
            RemoteFrontendGate::Claimable { owner: None }
        );
        assert_eq!(
            remote_frontend_gate_from_state(ClientConnectionPhase::Ready, Some(&shared), &mac,),
            RemoteFrontendGate::Visible
        );
        assert_eq!(
            remote_frontend_gate_from_state(ClientConnectionPhase::Ready, None, &mac),
            RemoteFrontendGate::Syncing
        );

        for (phase, expected) in [
            (
                ClientConnectionPhase::Connecting,
                RemoteFrontendGate::Connecting,
            ),
            (
                ClientConnectionPhase::Registering,
                RemoteFrontendGate::Reconnecting,
            ),
            (
                ClientConnectionPhase::Reconnecting,
                RemoteFrontendGate::Reconnecting,
            ),
            (ClientConnectionPhase::Syncing, RemoteFrontendGate::Syncing),
            (
                ClientConnectionPhase::Suspended,
                RemoteFrontendGate::Offline,
            ),
            (ClientConnectionPhase::Detached, RemoteFrontendGate::Offline),
        ] {
            assert_eq!(
                remote_frontend_gate_from_state(phase, Some(&vm_owns), &mac),
                expected
            );
        }

        assert_eq!(
            RemoteFrontendGate::Reconnecting.overlay_message(),
            Some((
                "Connection lost — Reconnecting…".to_string(),
                "Terminal will resume automatically".to_string(),
            ))
        );
        assert_eq!(
            RemoteFrontendGate::Claimable { owner: None }.overlay_message(),
            Some((
                "Terminal is available".to_string(),
                "Click or scroll to take control".to_string(),
            ))
        );
    }

    #[test]
    fn remote_move_uses_the_remote_source_id() {
        assert_eq!(remote_move_pane_id(41, 901, 42, 7, 3, 3).unwrap(), 7);
    }

    #[test]
    fn remote_move_rejects_self_and_cross_domain_moves() {
        assert!(remote_move_pane_id(42, 901, 42, 7, 3, 3).is_err());
        assert!(remote_move_pane_id(41, 901, 42, 7, 3, 4).is_err());
    }

    #[test]
    fn remote_move_rejects_duplicate_local_mirrors() {
        assert!(remote_move_pane_id(41, 7, 42, 7, 3, 3).is_err());
    }

    #[test]
    fn replacement_is_compared_with_the_last_fully_recovered_runtime() {
        assert!(!server_runtime_replaced(None, "server-b"));
        assert!(!server_runtime_replaced(Some("server-b"), "server-b"));
        assert!(server_runtime_replaced(Some("server-a"), "server-b"));
        // A failed recovery must keep comparing against server-a on its next
        // attempt even though the transport has already observed server-b.
        assert!(server_runtime_replaced(Some("server-a"), "server-b"));
    }

    #[test]
    fn recovery_resolves_materialized_then_planned_thread_workspaces() {
        let tree = codec::ThinkTermTree {
            projects: vec![codec::TtProject {
                id: "project".to_string(),
                threads: vec![
                    codec::TtThread {
                        id: "materialized".to_string(),
                        planned_workspace_name: Some("planned-old".to_string()),
                        materialized_workspace_name: Some("live-workspace".to_string()),
                        ..Default::default()
                    },
                    codec::TtThread {
                        id: "planned".to_string(),
                        planned_workspace_name: Some("planned-workspace".to_string()),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(
            thread_id_for_workspace(&tree, "live-workspace").as_deref(),
            Some("materialized")
        );
        assert_eq!(
            thread_id_for_workspace(&tree, "planned-workspace").as_deref(),
            Some("planned")
        );
        assert_eq!(thread_id_for_workspace(&tree, "missing"), None);
    }

    #[test]
    fn recovery_uses_the_authoritative_active_top_level_tab() {
        let state = codec::ThinkTermSessionState {
            projects: vec![codec::ThinkTermSessionProject {
                threads: vec![codec::ThinkTermSessionThread {
                    materialized_workspace_name: Some("thread-workspace".to_string()),
                    tabs: vec![
                        codec::ThinkTermSessionTab {
                            tab_id: 10,
                            is_active: false,
                            ..Default::default()
                        },
                        codec::ThinkTermSessionTab {
                            tab_id: 11,
                            is_active: true,
                            ..Default::default()
                        },
                    ],
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(
            active_remote_tabs_by_workspace(&state).get("thread-workspace"),
            Some(&11)
        );
    }

    #[test]
    fn missing_tab_mapping_is_recoverable_only_from_consistent_live_panes() {
        assert_eq!(consistent_remote_tab_id([11, 11, 11]), Some(11));
        assert_eq!(consistent_remote_tab_id([]), None);
        assert_eq!(consistent_remote_tab_id([11, 12]), None);
    }

    #[test]
    fn replacement_barrier_waits_for_every_frontend_slot() {
        let mut barrier = Some(FrontendRecoveryBarrier::new(
            9,
            HashMap::from([
                (FrontendRecoverySlot::Window(1), 41),
                (FrontendRecoverySlot::Window(2), 42),
            ]),
            None,
        ));
        assert_eq!(
            acknowledge_recovery_target(&mut barrier, FrontendRecoverySlot::Window(1), 41, 9, 9,),
            FrontendRecoveryAck::Pending
        );
        assert!(barrier.is_some());
        assert_eq!(
            acknowledge_recovery_target(&mut barrier, FrontendRecoverySlot::Window(2), 42, 9, 9,),
            FrontendRecoveryAck::Complete
        );
        assert!(barrier.is_none());
    }

    #[test]
    fn replacement_barrier_rejects_stale_generation_and_wrong_tab() {
        let mut barrier = Some(FrontendRecoveryBarrier::new(
            9,
            HashMap::from([(FrontendRecoverySlot::Primary, 41)]),
            None,
        ));
        assert_eq!(
            acknowledge_recovery_target(&mut barrier, FrontendRecoverySlot::Primary, 42, 9, 9,),
            FrontendRecoveryAck::Ignored
        );
        assert_eq!(
            acknowledge_recovery_target(&mut barrier, FrontendRecoverySlot::Primary, 41, 8, 9,),
            FrontendRecoveryAck::Ignored
        );
        assert!(barrier.is_some());
    }

    fn mirror(server: &str) -> MirrorOrigin {
        MirrorOrigin::Mirror(Some(server.to_string()))
    }

    #[test]
    fn stale_mirrors_from_a_replaced_runtime_are_reaped() {
        // The observed zombie: prepare_server_replacement wiped every map,
        // so nothing here consults a mapping -- identity alone condemns.
        assert_eq!(
            stale_mirrors_to_reap(
                [
                    (1, mirror("srv-a")),
                    (2, mirror("srv-a")),
                    (3, mirror("srv-a"))
                ],
                Some("srv-b"),
                Some("srv-b"),
                2,
            ),
            vec![1, 2, 3]
        );
    }

    #[test]
    fn mirrors_of_the_current_runtime_are_never_reaped() {
        // An ordinary reconnect keeps the same runtime; the reap must be a
        // strict no-op there.
        assert!(stale_mirrors_to_reap(
            [(1, mirror("srv-b")), (2, mirror("srv-b"))],
            Some("srv-b"),
            Some("srv-b"),
            2,
        )
        .is_empty());
    }

    #[test]
    fn a_replacement_in_flight_condemns_nothing() {
        // Client::remote_server_id flips at version bootstrap, long before
        // the replacement topology exists, and a server push during the
        // replacement's own Ensure calls spawns a resync that lands here
        // past a connection-generation guard that already matches. Judging
        // against the connected runtime there would condemn every mirror of
        // the session being rebuilt; judging against the committed one
        // would condemn the replacement's fresh panes. Stand down instead.
        let mirrors = [(1, mirror("srv-a")), (2, mirror("srv-b"))];
        assert!(stale_mirrors_to_reap(mirrors.clone(), Some("srv-a"), Some("srv-b"), 2).is_empty());
        assert!(stale_mirrors_to_reap(mirrors, Some("srv-b"), Some("srv-a"), 2).is_empty());
    }

    #[test]
    fn foreign_and_local_panes_sharing_a_tab_survive_the_sweep() {
        assert_eq!(
            stale_mirrors_to_reap(
                [
                    (1, MirrorOrigin::Foreign),
                    (2, mirror("srv-a")),
                    (3, MirrorOrigin::Foreign)
                ],
                Some("srv-b"),
                Some("srv-b"),
                1,
            ),
            vec![2]
        );
    }

    #[test]
    fn an_empty_response_condemns_nothing() {
        // A half-started server that answered with no panes must not take
        // the whole session down with it.
        assert!(
            stale_mirrors_to_reap([(1, mirror("srv-a"))], Some("srv-b"), Some("srv-b"), 0)
                .is_empty()
        );
    }

    #[test]
    fn mirrors_with_no_recorded_runtime_are_left_alone() {
        // Absence of evidence, in either direction, never condemns.
        assert!(stale_mirrors_to_reap(
            [(1, MirrorOrigin::Mirror(None))],
            Some("srv-b"),
            Some("srv-b"),
            1
        )
        .is_empty());
        assert!(stale_mirrors_to_reap([(1, mirror("srv-a"))], None, None, 1).is_empty());
    }

    #[test]
    fn only_the_latest_label_that_failed_is_kept() {
        let mut edits = LabelEdits::default();
        let first = edits.number(1);
        let second = edits.number(1);
        assert!(
            !edits.settle(1, first, false),
            "an earlier one failing late"
        );
        assert!(edits.settle(1, second, false), "the latest failing");
        // Told again on the next sync, under a new number.
        let again = edits.number(1);
        assert!(
            !edits.settle(1, second, false),
            "the old telling failing late"
        );
        assert!(!edits.settle(1, again, true));
        let gone = edits.number(2);
        edits.forget(2);
        assert!(!edits.settle(2, gone, false), "a mirror since removed");
        assert!(edits.latest.is_empty(), "numbers are let go");
    }
}

/// What the server is asked to put in a pane it makes: a command to run,
/// in a directory, or a plugin's page.
enum InPane {
    Command(Option<CommandBuilder>, Option<String>),
    Page(thinkterm_proto::PageSpec),
}

impl ClientDomain {
    /// Level-2 tab in a remote pane's stack: ask the server to make the
    /// pane -- spawning a command in it, or holding a page -- and insert it
    /// into ITS stack, then mirror it locally as a ClientPane. The caller
    /// performs the local stack insertion; the next resync converges both
    /// sides via the stable translated stack id.
    async fn spawn_in_stack(
        &self,
        base_pane_id: PaneId,
        what: InPane,
        focus: StackFocus,
    ) -> anyhow::Result<Arc<dyn Pane>> {
        let inner = self
            .inner()
            .ok_or_else(|| anyhow!("domain is not attached"))?;
        let _mutation = inner.begin_structure_mutation();

        let mux = Mux::get();
        let local_pane = mux
            .get_pane(base_pane_id)
            .ok_or_else(|| anyhow!("pane_id {} is invalid", base_pane_id))?;
        let pane = local_pane
            .downcast_ref::<ClientPane>()
            .ok_or_else(|| anyhow!("pane_id {} is not a ClientPane", base_pane_id))?;

        if focus == StackFocus::Preserve {
            // A background job must never claim another device's viewport.
            if inner.client.unix_socket_path().is_none() {
                bail!("spawn --stack requires a direct local connection");
            }
            if !pane.belongs_to_client(&inner)
                || !pane.belongs_to_remote_server(inner.client.remote_server_id().as_deref())
            {
                bail!("pane belongs to a stale client connection");
            }
            // The server sizes the new pane from the base, even in a tab
            // for which this client has never published a viewport.
            if let Some(why) = inner.remote_frontend_refusal() {
                bail!("{why}");
            }
        } else if !inner.prepare_remote_tab_input(pane.remote_tab_id()).await? {
            bail!("terminal is being operated on another device");
        }

        let (result, page) = match what {
            InPane::Command(command, command_dir) => {
                let command = self.command_spec_for(command.as_ref());
                let pane_id = pane.remote_pane_id;
                let spawned = match focus {
                    StackFocus::Activate => {
                        inner
                            .client
                            .spawn_pane_in_stack(codec::SpawnPaneInStack {
                                pane_id,
                                command,
                                command_dir,
                                domain: SpawnTabDomain::CurrentPaneDomain,
                            })
                            .await?
                    }
                    StackFocus::Preserve => {
                        // A queued request can outlive the connection. Bind it
                        // to the server that created this mirror's pane id.
                        let server_id = pane
                            .created_remote_server_id()
                            .filter(|id| !id.is_empty())
                            .context("cannot identify the pane's mux for spawn --stack")?;
                        inner
                            .client
                            .spawn_background_pane_in_stack(codec::SpawnBackgroundPaneInStack {
                                server_id: server_id.to_owned(),
                                pane_id,
                                command,
                                command_dir,
                            })
                            .await?
                    }
                };
                (spawned, None)
            }
            InPane::Page(page) => {
                let (spawned, page) = inner
                    .client
                    .spawn_page(codec::SpawnPage {
                        page,
                        place: codec::PagePlace::Stack {
                            pane_id: pane.remote_pane_id,
                        },
                        size: TerminalSize::default(),
                    })
                    .await?
                    .into_parts();
                (spawned, Some(page))
            }
        };

        if !thinkterm_proto::layout::terminal_size_is_plausible(&result.size) {
            bail!("the server described the new pane with an impossible size");
        }
        let mirror = ClientPane::new(
            &inner,
            result.tab_id,
            result.pane_id,
            result.size,
            "thinkterm",
            false,
        );
        mirror.set_page(page);
        let pane: Arc<dyn Pane> = Arc::new(mirror);
        mux.add_pane(&pane)?;

        Ok(pane)
    }

    /// A tab of `window` on the server -- a command spawned in it, or a
    /// page held in it -- and its mirror here.
    async fn spawn_tab(
        &self,
        size: TerminalSize,
        what: InPane,
        window: WindowId,
        beside: Option<PaneId>,
    ) -> anyhow::Result<Arc<Tab>> {
        let inner = self
            .inner()
            .ok_or_else(|| anyhow!("domain is not attached"))?;
        let _mutation = inner.begin_structure_mutation();

        // File the remote window under the workspace of the local window we
        // are spawning into, NOT the globally active workspace: with several
        // Spaces open the active workspace routinely belongs to a different
        // (even local) thread, and a remote window misfiled under that name
        // folds into the wrong window on every later attach.
        let workspace = Mux::get()
            .get_window(window)
            .map(|w| w.get_workspace().to_string())
            .unwrap_or_else(|| Mux::get().active_workspace());

        let (result, page) = match what {
            InPane::Command(command, command_dir) => {
                let spawned = inner
                    .client
                    .spawn_v2(SpawnV2 {
                        domain: SpawnTabDomain::DefaultDomain,
                        window_id: inner.local_to_remote_window(window),
                        size,
                        command: self.command_spec_for(command.as_ref()),
                        command_dir,
                        workspace: workspace.clone(),
                    })
                    .await?;
                (spawned, None)
            }
            InPane::Page(page) => {
                // The server says where the user was, from the pane in
                // focus as it numbers it: one of this connection's.
                let beside = beside
                    .and_then(|pane_id| Mux::get().get_pane(pane_id))
                    .and_then(|pane| {
                        let mirror = pane.downcast_ref::<ClientPane>()?;
                        mirror
                            .belongs_to_client(&inner)
                            .then(|| mirror.remote_pane_id())
                    });
                let (spawned, page) = inner
                    .client
                    .spawn_page(codec::SpawnPage {
                        page,
                        place: codec::PagePlace::Tab {
                            window_id: inner.local_to_remote_window(window),
                            workspace: workspace.clone(),
                            pane_id: beside,
                        },
                        size,
                    })
                    .await?
                    .into_parts();
                (spawned, Some(page))
            }
        };

        inner.record_remote_to_local_window_mapping(result.window_id, window);

        let mirror = ClientPane::new(
            &inner,
            result.tab_id,
            result.pane_id,
            size,
            "thinkterm",
            false,
        );
        mirror.set_page(page);
        let pane: Arc<dyn Pane> = Arc::new(mirror);
        let tab = Arc::new(Tab::new(&size));
        tab.assign_pane(&pane);
        inner.remove_old_tab_mapping(result.tab_id);
        inner.record_remote_to_local_tab_mapping(result.tab_id, tab.tab_id());

        let mux = Mux::get();
        mux.add_tab_and_active_pane(&tab)?;
        // The window was empty while the server answered, and an empty
        // window is what a pane removal's prune sweeps away; the tab then
        // needs a window of its own rather than a fatal error.
        let window = if mux.get_window(window).is_some() {
            window
        } else {
            let replacement = *mux.new_empty_window_for_domain(
                Some(workspace.clone()),
                None,
                Some(self.local_domain_id),
            );
            log::warn!(
                "local window {window} for the new tab was pruned while spawning; using {replacement}"
            );
            inner.record_remote_to_local_window_mapping(result.window_id, replacement);
            replacement
        };
        mux.add_tab_to_window(&tab, window)?;

        Ok(tab)
    }
}

#[async_trait(?Send)]
impl Domain for ClientDomain {
    fn supports_local_stack_spawn(&self) -> bool {
        matches!(&self.config, ClientDomainConfig::Unix(unix) if unix.proxy_command.is_none())
    }

    fn domain_id(&self) -> DomainId {
        self.local_domain_id
    }

    fn domain_name(&self) -> &str {
        self.config.name()
    }

    async fn domain_label(&self) -> String {
        self.label.to_string()
    }

    async fn spawn_pane(
        &self,
        _size: TerminalSize,
        _command: Option<CommandBuilder>,
        _command_dir: Option<String>,
    ) -> anyhow::Result<Arc<dyn Pane>> {
        anyhow::bail!("spawn_pane not implemented for ClientDomain")
    }

    /// Level-2 tab in a remote pane's stack: ask the server to spawn the
    /// pane and insert it into ITS stack, then mirror it locally as a
    /// ClientPane. The caller (Mux::spawn_pane_in_stack) performs the local
    /// stack insertion; the next resync converges both sides via the stable
    /// translated stack id.
    async fn spawn_pane_in_stack(
        &self,
        base_pane_id: PaneId,
        _size: TerminalSize,
        command: Option<CommandBuilder>,
        command_dir: Option<String>,
        focus: StackFocus,
    ) -> anyhow::Result<Arc<dyn Pane>> {
        self.spawn_in_stack(base_pane_id, InPane::Command(command, command_dir), focus)
            .await
    }

    /// A page as a level-2 tab in a remote pane's stack: the server makes
    /// its pane there, as it spawns a terminal for one.
    async fn spawn_page_in_stack(
        &self,
        base_pane_id: PaneId,
        _size: TerminalSize,
        page: thinkterm_proto::PageSpec,
    ) -> anyhow::Result<Arc<dyn Pane>> {
        self.spawn_in_stack(base_pane_id, InPane::Page(page), StackFocus::Activate)
            .await
    }

    /// The pane of a page is the server's to make: there is none of it
    /// here to make one from.
    fn new_page_pane(
        &self,
        _size: TerminalSize,
        _page: thinkterm_proto::PageSpec,
        _beside: Option<PaneId>,
    ) -> anyhow::Result<Arc<dyn Pane>> {
        anyhow::bail!("new_page_pane not implemented for ClientDomain")
    }

    async fn spawn_page(
        &self,
        size: TerminalSize,
        page: thinkterm_proto::PageSpec,
        window: WindowId,
        beside: Option<PaneId>,
    ) -> anyhow::Result<Arc<Tab>> {
        self.spawn_tab(size, InPane::Page(page), window, beside).await
    }

    async fn move_pane_to_stack(
        &self,
        source_local_pane_id: PaneId,
        target_tab_id: TabId,
        target_local_pane_id: PaneId,
    ) -> anyhow::Result<Arc<dyn Pane>> {
        let inner = self
            .inner()
            .ok_or_else(|| anyhow!("domain is not attached"))?;
        let _mutation = inner.begin_structure_mutation();
        let mux = Mux::get();

        let tab = mux
            .get_tab(target_tab_id)
            .ok_or_else(|| anyhow!("tab_id {target_tab_id} is invalid"))?;
        if tab.pane_index_for_pane(source_local_pane_id).is_none()
            || tab.pane_index_for_pane(target_local_pane_id).is_none()
        {
            bail!(
                "remote stack move requires source pane {source_local_pane_id} and \
                 target pane {target_local_pane_id} to be in tab {target_tab_id}"
            );
        }

        let source_pane = mux
            .get_pane(source_local_pane_id)
            .ok_or_else(|| anyhow!("source pane_id {source_local_pane_id} is invalid"))?;
        let target_pane = mux
            .get_pane(target_local_pane_id)
            .ok_or_else(|| anyhow!("target pane_id {target_local_pane_id} is invalid"))?;
        let source_client_pane = source_pane
            .downcast_ref::<ClientPane>()
            .ok_or_else(|| anyhow!("source pane_id {source_local_pane_id} is not a ClientPane"))?;
        let target_client_pane = target_pane
            .downcast_ref::<ClientPane>()
            .ok_or_else(|| anyhow!("target pane_id {target_local_pane_id} is not a ClientPane"))?;
        if !source_client_pane.belongs_to_client(&inner)
            || !target_client_pane.belongs_to_client(&inner)
        {
            bail!("remote stack move panes belong to different client connections");
        }

        let source_remote_pane_id = remote_move_pane_id(
            target_local_pane_id,
            target_client_pane.remote_pane_id(),
            source_local_pane_id,
            source_client_pane.remote_pane_id(),
            inner.local_domain_id,
            source_pane.domain_id(),
        )?;
        let target_remote_pane_id = target_client_pane.remote_pane_id();
        let target_remote_tab_id = target_client_pane.remote_tab_id();
        if source_client_pane.remote_tab_id() != target_remote_tab_id {
            inner.defer_resync();
            bail!(
                "remote stack move panes do not belong to the same remote tab: \
                 source={}, target={target_remote_tab_id}",
                source_client_pane.remote_tab_id()
            );
        }

        if !inner.prepare_remote_tab_input(target_remote_tab_id).await? {
            bail!("terminal is being operated on another device");
        }

        // This feature is restricted to one top-level tab. Apply the
        // already-validated move locally before the network round-trip so
        // dropping the drag preview does not reveal the old layout for one
        // RTT. A failed RPC schedules an authoritative resync, which restores
        // the server tree.
        tab.move_pane_to_stack(source_local_pane_id, target_local_pane_id)?;

        if let Err(err) = inner
            .client
            .move_pane_to_stack(codec::MovePaneToStack {
                source_pane_id: source_remote_pane_id,
                target_pane_id: target_remote_pane_id,
            })
            .await
        {
            inner.defer_resync();
            return Err(err).context("moving remote pane into stack");
        }

        source_client_pane.set_remote_tab_id(target_remote_tab_id);
        inner.defer_resync();
        Ok(source_pane)
    }

    async fn swap_panes(
        &self,
        tab_id: TabId,
        pane_id: PaneId,
        other_pane_id: PaneId,
    ) -> anyhow::Result<()> {
        let inner = self
            .inner()
            .ok_or_else(|| anyhow!("domain is not attached"))?;
        let _mutation = inner.begin_structure_mutation();
        let mux = Mux::get();

        let tab = mux
            .get_tab(tab_id)
            .ok_or_else(|| anyhow!("tab_id {tab_id} is invalid"))?;
        if tab.pane_index_for_pane(pane_id).is_none()
            || tab.pane_index_for_pane(other_pane_id).is_none()
        {
            bail!("remote swap requires panes {pane_id} and {other_pane_id} to be in tab {tab_id}");
        }

        let pane = mux
            .get_pane(pane_id)
            .ok_or_else(|| anyhow!("pane_id {pane_id} is invalid"))?;
        let other = mux
            .get_pane(other_pane_id)
            .ok_or_else(|| anyhow!("pane_id {other_pane_id} is invalid"))?;
        let client_pane = pane
            .downcast_ref::<ClientPane>()
            .ok_or_else(|| anyhow!("pane_id {pane_id} is not a ClientPane"))?;
        let other_client_pane = other
            .downcast_ref::<ClientPane>()
            .ok_or_else(|| anyhow!("pane_id {other_pane_id} is not a ClientPane"))?;
        if !client_pane.belongs_to_client(&inner) || !other_client_pane.belongs_to_client(&inner) {
            bail!("remote swap panes belong to different client connections");
        }

        let remote_pane_id = remote_move_pane_id(
            other_pane_id,
            other_client_pane.remote_pane_id(),
            pane_id,
            client_pane.remote_pane_id(),
            inner.local_domain_id,
            pane.domain_id(),
        )?;
        let remote_other_pane_id = other_client_pane.remote_pane_id();
        let remote_tab_id = other_client_pane.remote_tab_id();
        if client_pane.remote_tab_id() != remote_tab_id {
            inner.defer_resync();
            bail!(
                "remote swap panes do not belong to the same remote tab: \
                 {}, {remote_tab_id}",
                client_pane.remote_tab_id()
            );
        }

        if !inner.prepare_remote_tab_input(remote_tab_id).await? {
            bail!("terminal is being operated on another device");
        }

        // As for a stack move: in place here before the round-trip, so
        // dropping the drag preview does not show the old layout for one
        // RTT. A failed RPC schedules a resync, which restores the tree.
        tab.swap_panes(pane_id, other_pane_id)?;

        if let Err(err) = inner
            .client
            .swap_panes(codec::SwapPanes {
                pane_id: remote_pane_id,
                other_pane_id: remote_other_pane_id,
            })
            .await
        {
            inner.defer_resync();
            return Err(err).context("swapping remote panes");
        }

        inner.defer_resync();
        Ok(())
    }

    /// Forward the request to the remote; we need to translate the local ids
    /// to those that match the remote for the request, resync the changed
    /// structure, and then translate the results back to local
    async fn move_pane_to_new_tab(
        &self,
        pane_id: PaneId,
        window_id: Option<WindowId>,
        workspace_for_new_window: Option<String>,
    ) -> anyhow::Result<Option<(Arc<Tab>, WindowId)>> {
        let inner = self
            .inner()
            .ok_or_else(|| anyhow!("domain is not attached"))?;
        let _mutation = inner.begin_structure_mutation();

        let local_pane = Mux::get()
            .get_pane(pane_id)
            .ok_or_else(|| anyhow!("pane_id {} is invalid", pane_id))?;
        let pane = local_pane
            .downcast_ref::<ClientPane>()
            .ok_or_else(|| anyhow!("pane_id {} is not a ClientPane", pane_id))?;

        if !inner.prepare_remote_tab_input(pane.remote_tab_id()).await? {
            bail!("terminal is being operated on another device");
        }

        let remote_window_id =
            window_id.and_then(|local_window| self.local_to_remote_window_id(local_window));

        let result = inner
            .client
            .move_pane_to_new_tab(codec::MovePaneToNewTab {
                pane_id: pane.remote_pane_id,
                window_id: remote_window_id,
                workspace_for_new_window,
            })
            .await?;

        self.resync().await?;

        let local_tab_id = inner
            .remote_to_local_tab_id(result.tab_id)
            .ok_or_else(|| anyhow!("remote tab {} didn't resolve after resync", result.tab_id))?;

        let local_win_id = self
            .remote_to_local_window_id(result.window_id)
            .ok_or_else(|| {
                anyhow!(
                    "remote window {} didn't resolve after resync",
                    result.window_id
                )
            })?;

        let tab = Mux::get()
            .get_tab(local_tab_id)
            .ok_or_else(|| anyhow!("local tab {local_tab_id} is invalid"))?;

        Ok(Some((tab, local_win_id)))
    }

    async fn spawn(
        &self,
        size: TerminalSize,
        command: Option<CommandBuilder>,
        command_dir: Option<String>,
        window: WindowId,
    ) -> anyhow::Result<Arc<Tab>> {
        self.spawn_tab(size, InPane::Command(command, command_dir), window, None)
            .await
    }

    async fn split_pane(
        &self,
        source: SplitSource,
        tab_id: TabId,
        pane_id: PaneId,
        split_request: SplitRequest,
    ) -> anyhow::Result<Arc<dyn Pane>> {
        let inner = self
            .inner()
            .ok_or_else(|| anyhow!("domain is not attached"))?;
        let _mutation = inner.begin_structure_mutation();

        let mux = Mux::get();

        let tab = mux
            .get_tab(tab_id)
            .ok_or_else(|| anyhow!("tab_id {} is invalid", tab_id))?;
        let local_pane = mux
            .get_pane(pane_id)
            .ok_or_else(|| anyhow!("pane_id {} is invalid", pane_id))?;
        let pane = local_pane
            .downcast_ref::<ClientPane>()
            .ok_or_else(|| anyhow!("pane_id {} is not a ClientPane", pane_id))?;
        if !pane.belongs_to_client(&inner) {
            bail!("pane_id {pane_id} belongs to a stale client connection");
        }
        let target_remote_pane_id = pane.remote_pane_id();
        let target_remote_tab_id = pane.remote_tab_id();

        if !inner.prepare_remote_tab_input(target_remote_tab_id).await? {
            bail!("terminal is being operated on another device");
        }

        // A page to open there, rather than a command to run or a pane to
        // move: the server makes its pane, and this mirrors it.
        let mut page = None;
        let (command, command_dir, move_pane_id, moved_local_pane, source_tab_id) = match source {
            SplitSource::Spawn {
                command,
                command_dir,
            } => (command, command_dir, None, None, None),
            SplitSource::Page(spec) => {
                page = Some(spec);
                (None, None, None, None, None)
            }
            SplitSource::MovePane(source_local_pane_id) => {
                let source_pane = mux
                    .get_pane(source_local_pane_id)
                    .ok_or_else(|| anyhow!("source pane_id {source_local_pane_id} is invalid"))?;
                let source_client_pane =
                    source_pane.downcast_ref::<ClientPane>().ok_or_else(|| {
                        anyhow!("source pane_id {source_local_pane_id} is not a ClientPane")
                    })?;
                if !source_client_pane.belongs_to_client(&inner) {
                    bail!(
                        "source pane_id {source_local_pane_id} belongs to a different client connection"
                    );
                }
                let remote_source_pane_id = remote_move_pane_id(
                    pane_id,
                    target_remote_pane_id,
                    source_local_pane_id,
                    source_client_pane.remote_pane_id(),
                    inner.local_domain_id,
                    source_pane.domain_id(),
                )?;

                let target_index = tab
                    .pane_index_for_pane(pane_id)
                    .ok_or_else(|| anyhow!("pane_id {pane_id} is not in tab {tab_id}"))?;
                tab.validate_split_request(target_index, split_request)
                    .context("remote MovePane split preflight failed")?;
                let (_, _, source_tab_id) = mux
                    .resolve_pane_id(source_local_pane_id)
                    .ok_or_else(|| anyhow!("source pane_id {source_local_pane_id} is invalid"))?;

                (
                    None,
                    None,
                    Some(remote_source_pane_id),
                    Some((source_pane, remote_source_pane_id)),
                    Some(source_tab_id),
                )
            }
        };

        // Pane-tab dragging is currently restricted to one top-level tab.
        // Mirror that common case before waiting for the RPC so the old
        // layout is never exposed between the drag overlay disappearing and
        // the server response. Cross-tab callers retain the conservative
        // post-response update below.
        let optimistic_move_applied = if let Some((moved_pane, _)) = moved_local_pane.as_ref() {
            if source_tab_id == Some(tab_id) {
                mux.move_pane_to_split(moved_pane.pane_id(), tab_id, pane_id, split_request)?;
                true
            } else {
                false
            }
        } else {
            false
        };

        let asked = match page {
            Some(page) => inner
                .client
                .spawn_page(codec::SpawnPage {
                    page,
                    place: codec::PagePlace::Split {
                        pane_id: target_remote_pane_id,
                        split_request,
                    },
                    size: TerminalSize::default(),
                })
                .await
                .map(|opened| {
                    let (spawned, page) = opened.into_parts();
                    (spawned, Some(page))
                }),
            None => inner
                .client
                .split_pane(SplitPane {
                    domain: SpawnTabDomain::CurrentPaneDomain,
                    pane_id: target_remote_pane_id,
                    split_request,
                    command: self.command_spec_for(command.as_ref()),
                    command_dir,
                    move_pane_id,
                })
                .await
                .map(|spawned| (spawned, None)),
        };
        let (result, page) = match asked {
            Ok(answer) => answer,
            Err(err) => {
                // The transport may have failed after the server committed
                // the mutation. Always fetch the authoritative tree instead
                // of assuming that an RPC error means no structural change.
                inner.defer_resync();
                return Err(err);
            }
        };

        if let Some((moved_pane, expected_remote_pane_id)) = moved_local_pane {
            // The server must return the identity of the pane that it moved.
            // Treat anything else as a protocol/topology mismatch rather
            // than creating a second local mirror for that remote pane.
            if result.pane_id != expected_remote_pane_id {
                inner.defer_resync();
                bail!(
                    "remote MovePane returned pane {}, expected {}",
                    result.pane_id,
                    expected_remote_pane_id
                );
            }
            if result.tab_id != target_remote_tab_id {
                inner.defer_resync();
                bail!(
                    "remote MovePane returned tab {}, expected {}",
                    result.tab_id,
                    target_remote_tab_id
                );
            }

            let moved_client_pane = moved_pane
                .downcast_ref::<ClientPane>()
                .expect("MovePane source was validated as ClientPane");
            moved_client_pane.set_remote_tab_id(result.tab_id);

            if !optimistic_move_applied {
                if let Err(err) =
                    mux.move_pane_to_split(moved_pane.pane_id(), tab_id, pane_id, split_request)
                {
                    // The server has already committed the move. The mux
                    // helper guarantees that the local pane remains attached;
                    // force an authoritative tree sync to converge on the
                    // remote result.
                    inner.defer_resync();
                    return Err(err).context("mirroring remote MovePane locally");
                }
            }

            // Always converge with the server tree after the optimistic
            // local update, even if its TabResized notification was delayed.
            inner.defer_resync();
            return Ok(moved_pane);
        }

        if !thinkterm_proto::layout::terminal_size_is_plausible(&result.size) {
            bail!("the server described the new pane with an impossible size");
        }
        let mirror = ClientPane::new(
            &inner,
            result.tab_id,
            result.pane_id,
            result.size,
            "thinkterm",
            false,
        );
        mirror.set_page(page);
        let pane: Arc<dyn Pane> = Arc::new(mirror);

        let pane_index = match tab
            .iter_panes()
            .iter()
            .find(|p| p.pane.pane_id() == pane_id)
        {
            Some(p) => p.index,
            None => anyhow::bail!("invalid pane id {}", pane_id),
        };

        if let Err(err) = tab.split_and_insert(pane_index, split_request, Arc::clone(&pane)) {
            inner.defer_resync();
            return Err(err).context("mirroring remote split locally");
        }

        mux.add_pane(&pane)?;

        Ok(pane)
    }

    async fn attach(&self, window_id: Option<WindowId>) -> anyhow::Result<()> {
        // The local session host answers over a unix socket with nothing to
        // ask; a progress tab in the window being spawned into reads as an
        // error, and closing it leaves that window with no tab. Attach it
        // silently; remote domains keep the tab for prompts and failures.
        let ui = if self.is_local_session_host() {
            log::debug!("attaching the local session host without a progress tab");
            ConnectionUI::new_headless()
        } else {
            ConnectionUI::with_params(ConnectionUIParams {
                window_id,
                ..Default::default()
            })
        };
        let outcome = self
            .attach_with_ui_retry(
                window_id,
                ui.clone(),
                move || {
                    window_id.is_none_or(|window_id| Mux::get().get_window(window_id).is_some())
                        && !ui.abandoned()
                },
                Some(Duration::from_secs(60)),
                // Spawns attach on their own: the time budget, without the
                // try cap (see ATTACH_MAX_ATTEMPTS).
                None,
            )
            .await?;
        match outcome {
            AttachRetryOutcome::Attached => Ok(()),
            AttachRetryOutcome::Cancelled | AttachRetryOutcome::AbandonedAfterAttach => {
                bail!("attach cancelled because its window closed")
            }
        }
    }

    /// The local session host is never detached: not when its last window
    /// closes (the mux would drop it, and the next window spawns into it),
    /// and not by a detach action. Closing the GUI is what ends this
    /// connection.
    fn detachable(&self) -> bool {
        !self.is_local_session_host()
    }

    fn detach(&self) -> anyhow::Result<()> {
        self.perform_detach();
        Ok(())
    }

    fn state(&self) -> DomainState {
        if self.inner.lock().unwrap().is_some() {
            DomainState::Attached
        } else {
            DomainState::Detached
        }
    }
}

impl ClientDomain {
    /// Attach with one ConnectionUI shared by every attempt. Transient
    /// failures use 1s..10s exponential backoff; fatal failures return
    /// immediately. `max_attempts` bounds the connects a person starts (the
    /// GUI passes [`ATTACH_MAX_ATTEMPTS`]); `None` keeps retrying until
    /// `max_total` or `keep_going` stops it, which attaches at login, at
    /// startup and for spawns need while a VPN is still coming up.
    pub async fn attach_with_ui_retry(
        &self,
        window_id: Option<WindowId>,
        ui: ConnectionUI,
        keep_going: impl FnMut() -> bool,
        max_total: Option<Duration>,
        max_attempts: Option<usize>,
    ) -> anyhow::Result<AttachRetryOutcome> {
        struct RetryFlag<'a>(&'a std::sync::atomic::AtomicUsize, &'a AttachProgress);
        impl Drop for RetryFlag<'_> {
            fn drop(&mut self) {
                // Clear only when the last retry sequence ends: two callers
                // can be waiting on the same domain, and the survivor still
                // needs its attempt counter.
                if self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst) == 1 {
                    self.1.clear();
                }
            }
        }
        self.attach_retries
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let _in_flight = RetryFlag(&self.attach_retries, &self.attach_progress);

        let attempt_ui = ui.clone();
        let outcome = attach_with_retry_loop(
            self.domain_name(),
            ui,
            move || self.attach_with_ui_outcome(window_id, attempt_ui.clone()),
            keep_going,
            max_total,
            max_attempts,
            &self.attach_progress,
            AttachRetryTiming::default(),
        )
        .await?;

        if outcome == AttachRetryOutcome::AbandonedAfterAttach {
            // The last attempt attached, then lost the race with the user
            // closing its progress tab. Keep the transport from outliving
            // the UI that was supposed to host it.
            log::info!(
                "detaching domain {} because its connection UI was abandoned",
                self.local_domain_id
            );
            self.perform_detach();
        }

        Ok(outcome)
    }

    /// The body of Domain::attach, with a caller-supplied ConnectionUI so
    /// that a retrying caller can funnel every attempt into one UI tab
    /// instead of leaving a dead tab behind per attempt. On failure the UI
    /// is left open (the caller either retries into it or lets it linger to
    /// show the error); on success it is closed.
    pub async fn attach_with_ui(
        &self,
        window_id: Option<WindowId>,
        ui: ConnectionUI,
    ) -> anyhow::Result<()> {
        self.attach_with_ui_outcome(window_id, ui)
            .await
            .map(|_| ())
    }

    /// As [`Self::attach_with_ui`], but says whether this call installed the
    /// transport or found the domain already attached. The retry loop uses
    /// that to know what it may detach if the progress tab disappears while
    /// an attempt is finishing.
    async fn attach_with_ui_outcome(
        &self,
        window_id: Option<WindowId>,
        ui: ConnectionUI,
    ) -> anyhow::Result<AttachAttemptOutcome> {
        use std::sync::atomic::Ordering;

        if self.state() == DomainState::Attached {
            // Already attached
            ui.close();
            return Ok(AttachAttemptOutcome::AlreadyAttached);
        }

        // Connecting takes seconds (ssh handshake, auth, pane list) while
        // state() still reads Detached. A second attach started in that
        // window would run to finish_attach and replace the first one's
        // ClientInner with a fresh one whose remote<->local maps are empty,
        // duplicating every remote window as a second local mirror. Only one
        // attach may run; latecomers wait for its outcome.
        if self.attaching.swap(true, Ordering::SeqCst) {
            while self.attaching.load(Ordering::SeqCst) {
                smol::Timer::after(std::time::Duration::from_millis(100)).await;
            }
            if self.state() == DomainState::Attached {
                ui.close();
                return Ok(AttachAttemptOutcome::AlreadyAttached);
            }
            anyhow::bail!("a concurrent attach attempt for this domain failed");
        }

        let result = self.attach_with_ui_impl(window_id, ui).await;
        self.attaching.store(false, Ordering::SeqCst);
        wake_thinkterm_frontend();
        result.map(|()| AttachAttemptOutcome::AttachedHere)
    }

    async fn initial_panes(
        client: &Client,
        ui: &ConnectionUI,
    ) -> anyhow::Result<ListPanesResponse> {
        ui.output_str("Version check OK!  Requesting pane list...\n");
        let panes = with_attach_timeout(client.list_panes(), Duration::from_secs(150)).await?;
        ui.output_str(&format!(
            "Server has {} tabs.  Attaching to local UI...\n",
            panes.tabs.len()
        ));
        Ok(panes)
    }

    async fn register_initial_client(
        &self,
        client: Client,
        window_id: Option<WindowId>,
        ui: &ConnectionUI,
    ) -> anyhow::Result<()> {
        ui.output_str("Checking server version\n");
        client.verify_version_compat(ui).await?;
        let panes = Self::initial_panes(&client, ui).await?;
        Self::finish_attach(self.local_domain_id, client, panes, window_id)
    }

    async fn attach_ssh(
        &self,
        ssh: &SshDomain,
        passwords: &StoredPasswords,
        window_id: Option<WindowId>,
        ui: &ConnectionUI,
    ) -> anyhow::Result<()> {
        use crate::remote_update::{RemoteInstallOutcome, RemoteUpdateOutcome};

        let domain_id = self.local_domain_id;
        let connect = || {
            let ssh = ssh.clone();
            let passwords = passwords.clone();
            let mut ui = ui.clone();
            spawn_into_new_thread(move || {
                Client::new_ssh_with_passwords(domain_id, &ssh, passwords, &mut ui)
            })
        };

        let first = match connect().await {
            Ok(first) => first,
            Err(err) => {
                let Some(missing) = err.downcast_ref::<crate::client::RemoteMuxMissing>() else {
                    return Err(err);
                };
                let host = missing.host.clone();
                let ssh = ssh.clone();
                let passwords = passwords.clone();
                let ui = ui.clone();
                let install = spawn_into_new_thread(move || {
                    crate::remote_update::offer_remote_install_with_passwords(&ssh, passwords, &ui)
                });
                match install.await {
                    Ok(RemoteInstallOutcome::Installed) => connect().await?,
                    Ok(RemoteInstallOutcome::Declined) => {
                        return Err(crate::client::RemoteInstallDeclined { host }.into());
                    }
                    Ok(RemoteInstallOutcome::Unavailable) => return Err(err),
                    Err(why) => {
                        return Err(err.context(format!("Installing ThinkTerm failed: {why:#}")))
                    }
                }
            }
        };

        let register = |(client, fallback): (Client, Option<crate::client::SshFallback>)| async move {
            let Some(fallback) = fallback else {
                return self.register_initial_client(client, window_id, ui).await;
            };
            let Err(err) = self
                .register_initial_client(client.clone(), window_id, ui)
                .await
            else {
                return Ok(());
            };
            // Retry only a broken transport, before any pane has been
            // installed. Never turn a server refusal into another sign-in.
            if ui.abandoned() || !fallback.should_retry(&err) {
                return Err(err);
            }
            client.close();
            ui.output_str("QUIC disconnected during attach. Continuing over SSH.\n");
            let ssh = ssh.clone();
            let passwords = passwords.clone();
            let mut proxy_ui = ui.clone();
            let proxy = spawn_into_new_thread(move || {
                fallback.connect(domain_id, &ssh, passwords, &mut proxy_ui)
            })
            .await?;
            self.register_initial_client(proxy, window_id, ui).await
        };

        let Err(err) = register(first).await else {
            return Ok(());
        };
        // An incompatible client was closed by verify_version_compat.
        // Offer to update the remote once, on the same route.
        let Some(mismatch) = err.downcast_ref::<crate::client::IncompatibleVersionError>() else {
            return Err(err);
        };
        let update = {
            let ssh = ssh.clone();
            let passwords = passwords.clone();
            let ui = ui.clone();
            let mismatch = mismatch.clone();
            spawn_into_new_thread(move || {
                crate::remote_update::offer_remote_update_with_passwords(
                    &ssh, passwords, &ui, &mismatch,
                )
            })
        };
        match update.await {
            Ok(RemoteUpdateOutcome::Updated { restarted: true }) => {
                ui.output_str("Reconnecting to the updated server\n");
                register(connect().await?).await
            }
            Ok(_) => Err(err),
            Err(why) => {
                ui.output_str(&format!("Remote update failed: {why:#}\n"));
                Err(err)
            }
        }
    }

    async fn attach_with_ui_impl(
        &self,
        window_id: Option<WindowId>,
        ui: ConnectionUI,
    ) -> anyhow::Result<()> {
        let domain_id = self.local_domain_id;
        let activity = mux::activity::Activity::new();
        let title = match self.attach_attempt_progress() {
            Some((attempt, total)) => format!("ThinkTerm: Connecting... ({attempt}/{total})"),
            None => "ThinkTerm: Connecting...".to_string(),
        };
        ui.title(&title);

        ui.async_run_and_log_error({
            let ui = ui.clone();
            async move {
                let unix = match &self.config {
                    ClientDomainConfig::Ssh(ssh) => {
                        let saved = self
                            .ssh_connection_config()
                            .unwrap_or_else(|| SshConnectionConfig::new(ssh.clone()));
                        return self
                            .attach_ssh(&saved.domain, &saved.passwords, window_id, &ui)
                            .await;
                    }
                    ClientDomainConfig::Tls(tls) => {
                        let tls = tls.clone();
                        let mut tls_ui = ui.clone();
                        let client = spawn_into_new_thread(move || {
                            Client::new_tls(domain_id, &tls, &mut tls_ui)
                        })
                        .await?;
                        return self.register_initial_client(client, window_id, &ui).await;
                    }
                    ClientDomainConfig::Unix(unix) => unix,
                };
                let connect = || {
                    let unix = unix.clone();
                    let mut ui = ui.clone();
                    spawn_into_new_thread(move || {
                        Client::new_unix_domain(Some(domain_id), &unix, true, &mut ui, false)
                    })
                };
                let mut client = connect().await?;
                ui.output_str("Checking server version\n");
                let verified = client.verify_version_compat(&ui).await;
                // The session server of this machine is brought to this
                // client's build whenever the two differ, codec mismatch or
                // not: the running one hands its panes over and exits. A
                // failed takeover leaves a compatible server serving and
                // an incompatible one refused as before. A newer release
                // is not brought back: compatible it serves, incompatible
                // it is refused without trying.
                if self.config.is_local_session_host() {
                    let needs_takeover = match &verified {
                        Ok(info) => {
                            info.version_string != config::wezterm_version()
                                && !crate::local_update::server_is_newer(&info.version_string)
                        }
                        Err(err)
                            if err
                                .downcast_ref::<crate::client::IncompatibleVersionError>()
                                .is_some_and(|mismatch| {
                                    !crate::local_update::server_is_newer(&mismatch.version)
                                }) =>
                        {
                            true
                        }
                        // A stalled handshake or a refused registration is
                        // not something a takeover repairs.
                        Err(_) => return Err(verified.unwrap_err()),
                    };
                    let taken_over = if needs_takeover {
                        let outcome = {
                            let unix = unix.clone();
                            let ui = ui.clone();
                            spawn_into_new_thread(move || {
                                crate::local_update::take_over_local_server(&unix, &ui)
                            })
                            .await
                        };
                        match outcome {
                            Ok(true) => {
                                ui.output_str("Reconnecting to the updated server\n");
                                // The lease state stashed from the old server
                                // carries its generations; the successor's
                                // start over.
                                *self.early_remote_state.lock().unwrap() =
                                    EarlyRemoteState::default();
                                client = connect().await?;
                                client.verify_version_compat(&ui).await?;
                                true
                            }
                            Ok(false) => false,
                            Err(takeover_err) => {
                                ui.output_str(&format!("Local update failed: {takeover_err:#}\n"));
                                false
                            }
                        }
                    } else {
                        false
                    };
                    if needs_takeover && !taken_over && !cfg!(unix) {
                        // The running server could not hand over: one from
                        // before Windows had the handoff, or one that refused.
                        // A server that still speaks our codec keeps serving;
                        // one that does not is stopped, and the reconnect
                        // starts this build's server. Its terminals end, which
                        // is what an update without a handoff means here.
                        match &verified {
                            Ok(info) => log::info!(
                                "the session server runs ThinkTerm {} and this is {}; it could \
                                 not hand over, so it keeps serving",
                                info.version_string,
                                config::wezterm_version()
                            ),
                            Err(err) => {
                                ui.output_str(&format!(
                                    "The running session server cannot be used ({err:#}) and \
                                     could not hand its sessions over; stopping it and \
                                     starting this build's server. Its terminals end.\n"
                                ));
                                let pid_file = config::configuration().daemon_options.pid_file();
                                let socket = unix.socket_path();
                                let outcome = spawn_into_new_thread(move || {
                                    mux::session_server::stop(
                                        &pid_file,
                                        &socket,
                                        std::time::Duration::from_secs(10),
                                    )
                                })
                                .await;
                                match outcome {
                                    Ok(mux::session_server::StopOutcome::NotRunning) => {
                                        // A server left by a build that wrote no pid
                                        // file cannot be found; only a person can
                                        // stop that one.
                                        ui.output_str(
                                            "Nothing holds the session server's pid file, so it \
                                             cannot be stopped from here: stop thinkterm-mux-server \
                                             by hand, then start ThinkTerm again.\n",
                                        );
                                        verified?;
                                    }
                                    Ok(_) => {
                                        ui.output_str("Reconnecting to a fresh server\n");
                                        *self.early_remote_state.lock().unwrap() =
                                            EarlyRemoteState::default();
                                        client = connect().await?;
                                        client.verify_version_compat(&ui).await?;
                                    }
                                    Err(stop_err) => {
                                        ui.output_str(&format!(
                                            "Could not stop the session server: {stop_err:#}\n"
                                        ));
                                        verified?;
                                    }
                                }
                            }
                        }
                    } else if needs_takeover && !taken_over {
                        verified?;
                    }
                } else {
                    verified?;
                }
                let panes = Self::initial_panes(&client, &ui).await?;
                ClientDomain::finish_attach(domain_id, client, panes, window_id)
            }
        })
        .await
        .map_err(|e| {
            ui.output_str(&format!("Error during attach: {:#}\n", e));
            e
        })?;

        // Announce the new connection before asking it anything, so that the
        // answer — and any push that overtakes it — is measured against this
        // connection rather than the last one.
        let connection_generation = self
            .connection_generation()
            .ok_or_else(|| anyhow!("domain detached immediately after attach"))?;
        deliver_thinkterm_connected(self.config.name(), connection_generation);

        // The sidebar structure lives on the server. Fetching it is not worth
        // failing an otherwise-good attach over: without it the Space simply
        // shows no rows until the next push or reconnect. For the local
        // session host the fetch is what starts the mirror of the local Spaces.
        if let Err(err) =
            with_attach_timeout(self.fetch_thinkterm_tree(), Duration::from_secs(30)).await
        {
            log::warn!(
                "domain {}: failed to fetch the ThinkTerm tree: {}",
                self.local_domain_id,
                attach_failure(&err)
            );
        }
        // Before the attach returns, so a window opened on these mirrors
        // opens on that tab; failing, they stay on their first one.
        if let Err(err) = with_attach_timeout(
            self.select_server_active_tabs(window_id),
            Duration::from_secs(30),
        )
        .await
        {
            log::warn!(
                "domain {}: failed to select the active tabs: {}",
                self.local_domain_id,
                attach_failure(&err)
            );
        }

        // Same failure policy: agent statuses are a nicety, not worth
        // failing an attach over; the push path catches us up on the
        // next state change regardless.
        if let Err(err) =
            with_attach_timeout(self.fetch_agent_statuses(), Duration::from_secs(30)).await
        {
            log::warn!(
                "domain {}: failed to fetch agent statuses: {}",
                self.local_domain_id,
                attach_failure(&err)
            );
        }
        if let Err(err) =
            with_attach_timeout(self.fetch_foreground_programs(), Duration::from_secs(30)).await
        {
            log::warn!(
                "domain {}: failed to fetch foreground programs: {}",
                self.local_domain_id,
                attach_failure(&err)
            );
        }

        if let Some(inner) = self.inner() {
            inner.client.mark_ready();
        }

        ui.output_str("Attached!\n");
        drop(activity);
        ui.close();
        Ok(())
    }
}

#[cfg(test)]
mod reattach_viewport_tests {
    use super::{reattach_viewport_fallback, remote_tab_panes};
    use mux::pane::PaneId;
    use mux::tab::{PaneEntry, PaneNode, PaneStackEntry, SplitDirection, SplitDirectionAndSize};
    use mux::renderable::StableCursorPosition;
    use std::collections::HashSet;
    use wezterm_term::TerminalSize;

    fn size(rows: usize, cols: usize) -> TerminalSize {
        TerminalSize {
            rows,
            cols,
            pixel_width: cols * 8,
            pixel_height: rows * 16,
            dpi: 96,
        }
    }

    fn entry(tab_id: usize, pane_id: PaneId) -> PaneEntry {
        PaneEntry {
            window_id: 1,
            tab_id,
            pane_id,
            title: format!("pane {pane_id}"),
            size: size(24, 80),
            working_dir: None,
            is_active_pane: false,
            is_zoomed_pane: false,
            alt_screen: false,
            workspace: "default".to_string(),
            cursor_pos: StableCursorPosition::default(),
            physical_top: 0,
            top_row: 0,
            left_col: 0,
            tty_name: None,
        }
    }

    fn pane_viewport(pane_id: PaneId) -> codec::ClientPaneViewport {
        codec::ClientPaneViewport {
            pane_id,
            size: size(24, 40),
            frame: size(24, 40),
        }
    }

    #[test]
    fn refused_geometry_leaves_input_the_latest_accepted_report() {
        let mut cache = super::ReportedViewports::default();
        let grid = |cols| codec::ClientViewport::CellGrid {
            size: size(24, cols),
        };
        let previous = cache.sent(7, grid(80));
        let recovering = previous.revision;
        let rejected = cache.sent(7, grid(100));
        cache.replied(7, previous, &Ok(()));
        let refusal = crate::client::RemoteRpcError {
            reason: "pane moved".into(),
        };
        cache.replied(7, rejected, &Err::<(), _>(refusal.into()));
        cache.restored(7, recovering, None);
        assert_eq!(cache.tabs[&7].accepted.as_ref().unwrap().viewport, grid(80));
        assert_eq!(cache.tabs[&7].latest().unwrap().viewport, grid(80));
    }

    #[test]
    fn recovery_cannot_replace_or_remove_a_newer_report() {
        let mut cache = super::ReportedViewports::default();
        let grid = |cols| codec::ClientViewport::CellGrid {
            size: size(24, cols),
        };
        let old = cache.sent(7, grid(80));
        let newer = cache.sent(7, grid(100));
        cache.replied(
            7,
            newer.clone(),
            &Err::<(), _>(anyhow::anyhow!("disconnected")),
        );
        cache.restored(7, old.revision, Some(grid(60)));
        cache.restored(7, old.revision, None);
        assert!(cache.is_current(7, newer.revision));
        cache.restored(7, newer.revision, Some(grid(100)));
        cache.replied(7, old, &Ok(()));
        assert_eq!(
            cache.tabs[&7].accepted.as_ref().unwrap().viewport,
            grid(100)
        );
    }

    #[test]
    fn first_named_stack_preserves_the_leaf_and_does_not_alias_another_stack() {
        use super::local_stack_id;
        let ids = Default::default();
        let leaf = mux::tab::alloc_pane_stack_id();
        assert_eq!(local_stack_id(&ids, 42, || Some(leaf)), leaf);
        assert_eq!(local_stack_id(&ids, 42, || panic!("already mapped")), leaf);
        let split = local_stack_id(&ids, 43, || Some(leaf));
        assert_ne!(split, leaf);
        assert_eq!(local_stack_id(&ids, 43, || None), split);
        assert_ne!(local_stack_id(&ids, 44, || None), leaf);
    }

    #[test]
    fn stack_id_lookup_releases_dead_stacks_and_keeps_single_panes() {
        use super::local_stack_id;
        let ids = Default::default();
        let leaf = local_stack_id(&ids, 1, || None);
        let live = HashSet::from([leaf]);
        for remote in 2..258 {
            assert_ne!(local_stack_id(&ids, remote, || Some(leaf)), leaf);
            let mut ids = ids.lock().unwrap();
            ids.retain_live(&live);
            assert_eq!(ids.by_remote.len(), 1);
            assert_eq!(ids.locals, live);
        }
        assert_eq!(local_stack_id(&ids, 1, || panic!("still live")), leaf);
        ids.lock().unwrap().retain_live(&HashSet::new());
        assert_eq!(local_stack_id(&ids, 300, || Some(leaf)), leaf);
    }

    #[test]
    fn remote_tab_panes_groups_leaves_splits_and_stacks_by_tab() {
        let tabs = vec![
            PaneNode::Split {
                left: Box::new(PaneNode::Leaf(entry(6, 9))),
                right: Box::new(PaneNode::Stack(PaneStackEntry {
                    active: 0,
                    panes: vec![entry(6, 12), entry(6, 13)],
                    pane_stack_id: None,
                })),
                node: SplitDirectionAndSize {
                    direction: SplitDirection::Horizontal,
                    first: size(24, 40),
                    second: size(24, 40),
                },
            },
            PaneNode::Leaf(entry(7, 20)),
            PaneNode::Empty,
        ];
        let panes = remote_tab_panes(&tabs);
        assert_eq!(panes.len(), 2);
        assert_eq!(panes[&6], HashSet::from([9, 12, 13]));
        assert_eq!(panes[&7], HashSet::from([20]));
    }

    #[test]
    fn a_viewport_whose_panes_are_all_present_is_replayed_as_it_is() {
        let viewport = codec::ClientViewport::Native {
            size: size(24, 80),
            panes: vec![pane_viewport(9), pane_viewport(12)],
        };
        assert_eq!(
            reattach_viewport_fallback(&viewport, &HashSet::from([9, 12, 13])),
            None
        );
    }

    #[test]
    fn a_viewport_naming_a_missing_pane_falls_back_to_the_tab_size_alone() {
        // The shape of the 2026-09-16 outage: pane 9 left tab 6 while the
        // transport was down and the recorded viewport still named it.
        let viewport = codec::ClientViewport::Native {
            size: size(50, 200),
            panes: vec![pane_viewport(9), pane_viewport(12)],
        };
        assert_eq!(
            reattach_viewport_fallback(&viewport, &HashSet::from([12, 13])),
            Some(codec::ClientViewport::Native {
                size: size(50, 200),
                panes: Vec::new(),
            })
        );
    }

    #[test]
    fn paneless_and_cell_grid_viewports_never_need_a_fallback() {
        let empty = HashSet::new();
        let paneless = codec::ClientViewport::Native {
            size: size(24, 80),
            panes: Vec::new(),
        };
        assert_eq!(reattach_viewport_fallback(&paneless, &empty), None);
        let grid = codec::ClientViewport::CellGrid { size: size(24, 80) };
        assert_eq!(reattach_viewport_fallback(&grid, &empty), None);
    }
}

#[cfg(test)]
mod attach_deadline_tests {
    use super::*;

    #[test]
    fn an_unanswered_attach_request_cannot_hold_syncing_forever() {
        smol::block_on(async {
            let result: anyhow::Result<()> = with_attach_timeout(
                std::future::pending(),
                Duration::from_millis(10),
            )
            .await;
            assert!(result.unwrap_err().to_string().contains("did not complete"));
            assert_eq!(
                with_attach_timeout(async { Ok(7) }, Duration::from_secs(1))
                    .await
                    .unwrap(),
                7
            );
        });
    }
}

#[cfg(test)]
mod remote_mirror_tests {
    use super::RemoteMirror;
    use std::collections::HashMap;

    /// A snapshot asked for before a push and answered after it does not
    /// undo the push; panes it was not pushed for take the snapshot's word.
    #[test]
    fn a_push_while_a_snapshot_is_on_its_way_stands() {
        let mut mirror = RemoteMirror::default();
        mirror.record(1, Some("working"));
        mirror.record(2, Some("working"));
        let asked = mirror.mark();
        // Pane 1 finishes, pane 2 goes, while the snapshot is on its way;
        // the snapshot was made before either.
        mirror.record(1, Some("done"));
        mirror.record(2, None);
        let snapshot = HashMap::from([(1, "working"), (2, "working"), (3, "blocked")]);
        let taken = mirror.take_snapshot(snapshot, asked);
        assert_eq!(taken, HashMap::from([(1, "done"), (3, "blocked")]));
        assert_eq!(mirror.get(1), Some("done"));
        assert_eq!(mirror.get(2), None);

        // A snapshot asked for after them is the server's word for all.
        let asked = mirror.mark();
        let taken = mirror.take_snapshot(HashMap::from([(1, "idle")]), asked);
        assert_eq!(taken, HashMap::from([(1, "idle")]));
    }

    /// Two snapshots asked for with no push between them, answered in the
    /// other order: the server made the later one later, and the earlier one,
    /// answered last, does not undo it.
    #[test]
    fn of_two_snapshots_with_no_push_between_the_later_one_stands() {
        let mut mirror = RemoteMirror::default();
        mirror.record(1, Some("working"));
        let first = mirror.mark();
        let second = mirror.mark();
        assert!(second > first);
        let taken = mirror.take_snapshot(HashMap::from([(1, "done")]), second);
        assert_eq!(taken, HashMap::from([(1, "done")]));
        let late = mirror.take_snapshot(HashMap::from([(1, "working")]), first);
        assert_eq!(late, HashMap::from([(1, "done")]), "as it stood");
        assert_eq!(mirror.get(1), Some("done"));
    }

    /// Two snapshots on their way at once, the later one answered first: the
    /// earlier one, older, does not undo it, nor a push between them.
    #[test]
    fn an_older_snapshot_answered_last_is_not_taken() {
        let mut mirror = RemoteMirror::default();
        mirror.record(1, Some("working"));
        let first = mirror.mark();
        mirror.record(1, Some("done"));
        mirror.record(2, None);
        let second = mirror.mark();
        let taken = mirror.take_snapshot(HashMap::from([(1, "done"), (3, "idle")]), second);
        assert_eq!(taken, HashMap::from([(1, "done"), (3, "idle")]));
        let late = mirror.take_snapshot(
            HashMap::from([(1, "working"), (2, "working"), (3, "idle")]),
            first,
        );
        assert_eq!(
            late,
            HashMap::from([(1, "done"), (3, "idle")]),
            "as it stood"
        );
        assert_eq!(mirror.get(1), Some("done"));
        assert_eq!(mirror.get(2), None);
    }
}
