//! The protocol moved to QUIC, as the desktop moves it
//! (`wezterm-client/src/quic_way.rs`; `docs/thinkterm/quic.md`).
//!
//! Signed in over SSH, the phone runs `thinkterm cli quic-creds` on the
//! host with a fresh key kept in memory for that host's reconnects, and is told
//! where the host's mux server listens for QUIC and the key it answers
//! with. It connects, accepting that key and no other (`thinkterm_quic`),
//! and the protocol goes over QUIC from then on. The SSH session stays
//! beside it for what only SSH carries -- the tab icons, uploads, the chat,
//! the server status page -- and is signed in to again should it be lost
//! while QUIC goes on (`ssh::carry`): a network that changes under the
//! phone ends its TCP connections, and QUIC moves to the new network.
//!
//! Whatever goes wrong on the way leaves the protocol on SSH, as it always
//! was, and QUIC is not tried for that host again for a while, by any of
//! the app's connections. What the server said is kept for the next
//! connection: a reconnect dials it at once, beside the SSH sign-in, and
//! the terminal is back in a couple of round trips.
//!
//! A host reached over the phone's own network is tried there, at those of
//! its names and addresses that are not the app's own tailnet's. One the
//! sign-in reached through the app's own tailnet node is tried through the
//! node too, where the person lets it (`SshParams::quic_tailnet`), as the
//! desktop tries one (`over_tailnet` there): its datagrams go to the one
//! address the node has for the machine, through the node alone, never by
//! the phone's own network. What the host's server said, and how long QUIC
//! waits after failing, are each way's own, and what was said is kept for
//! the host's addresses and its key as approved then, and for the tailnet
//! as it was. A host behind a jump host, or run with a remote command of
//! its own, stays on SSH.

use crate::cli::Cli;
use crate::ssh::SshParams;
use anyhow::{anyhow, Context, Result};
use codec::Pdu;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};
use thinkterm_quic::diagnostics::{failure_kind, ConnectionLog};
use thinkterm_quic::{Dialed, Identity, QuicStream};

/// How long a connection may take after signing in over SSH, and from
/// what the server said last time.
pub(crate) const DIAL_TIMEOUT: Duration = Duration::from_secs(4);
pub(crate) const REDIAL_TIMEOUT: Duration = Duration::from_secs(3);

/// How long QUIC goes alone before the SSH proxy is started beside it, the
/// first there carrying the protocol: longer than the second after which
/// QUIC sends a lost first packet again, so one lost packet does not leave
/// a connection on SSH; where UDP does not get through, SSH carries it that
/// much later, not a whole `DIAL_TIMEOUT` later.
pub(crate) const HEAD_START: Duration = Duration::from_millis(1200);

/// The head start of a reconnect without asking over SSH (see
/// `HEAD_START`), as the desktop's: half as long again as the two round
/// trips it takes, by the last connection's reckoning, and this much more,
/// but no less than `HEAD_START` and no more than `REDIAL_TIMEOUT`.
const REDIAL_HEAD_START_MARGIN: Duration = Duration::from_millis(50);

/// How long `cli quic-creds` may take, starting the server included, and
/// the most it may print.
pub(crate) const CREDS_TIMEOUT: Duration = Duration::from_secs(20);
pub(crate) const CREDS_MAX: usize = 4 * 1024;

/// How long the host's names may take to look up.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(3);

/// After QUIC fails, how long before it is tried again: doubling each
/// time, up to the most.
const BACKOFF_FIRST: Duration = Duration::from_secs(10 * 60);
const BACKOFF_MOST: Duration = Duration::from_secs(8 * 60 * 60);

/// The most hosts kept waiting, and the most tickets kept.
const HOSTS_KEPT: usize = 64;

/// How much sooner than the server forgets the phone's key the phone stops
/// counting on it; and the longest it counts on it whatever the server
/// says.
const TICKET_MARGIN: Duration = Duration::from_secs(10 * 60);
const TICKET_MOST: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// A connection over QUIC that ends sooner than this by itself never really
/// got going, as on the desktop (`SHORT_SESSION`).
pub(crate) const SHORT_SESSION: Duration = Duration::from_secs(15);

/// When a connection over QUIC began, by two clocks. `Instant` stands still
/// while the phone sleeps, and the wall clock may be set: one that lasted
/// past `SHORT_SESSION` by either did not end as soon as it began. A phone
/// that slept an hour beside a connection made seconds before has had it
/// for an hour, whatever ends it when it wakes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Began {
    pub(crate) at: Instant,
    wall: SystemTime,
}

impl Began {
    pub(crate) fn now() -> Self {
        Self {
            at: Instant::now(),
            wall: SystemTime::now(),
        }
    }

    fn lasted(&self, long: Duration) -> bool {
        self.at.elapsed() >= long || self.wall.elapsed().is_ok_and(|wall| wall >= long)
    }

    /// As long before as `by`, for tests that do not wait that long: by the
    /// wall clock, and by the monotonic one where it reaches back that far
    /// (one that has run for less since the device started does not).
    /// Either says it lasted (`lasted`).
    #[cfg(test)]
    pub(crate) fn earlier(self, by: Duration) -> Self {
        Self {
            at: self.at.checked_sub(by).unwrap_or(self.at),
            wall: self.wall - by,
        }
    }
}

/// The status `thinkterm cli` exits with when it cannot reach a mux server
/// (`ServerUnreachable` in `wezterm/src/cli/mod.rs`).
const CLI_SERVER_UNREACHABLE: u32 = 4;

/// The way QUIC goes to a host, which tells it apart from the same host
/// reached the other way: what its server said, and how long QUIC waits
/// after failing, are each way's own, as on the desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Path {
    /// Over the phone's own network.
    System,
    /// Through the app's own tailnet node, to the machine it has by `host`:
    /// the name, or address, the sign-in reached it by.
    Tailnet { host: String },
}

impl Path {
    /// What QUIC keeps knows the host `base` by, this way.
    fn id(&self, base: &str) -> String {
        match self {
            Self::System => base.to_string(),
            Self::Tailnet { .. } => format!("tailnet:{base}"),
        }
    }

    /// What the performance report calls it, as it does SSH's way
    /// (`ssh::Way::label`).
    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Tailnet { .. } => "tailnet",
        }
    }
}

/// Where QUIC may be tried for a host: who signs in where, which tells
/// hosts apart, the way it goes and the names it goes by.
#[derive(Clone)]
pub(crate) struct Target {
    pub(crate) log: ConnectionLog,
    /// `user@host:port`, whichever way the host is reached.
    base: String,
    path: Path,
    /// `base` as the way has it (`Path::id`): what QUIC keeps knows the
    /// host by.
    id: String,
    /// The names QUIC asks the host's addresses of: the host's own, then
    /// those of its other addresses; through the node, the one the sign-in
    /// reached it by.
    hosts: Vec<String>,
    /// Every name and address the person has for the host, whichever way it
    /// goes: what the server says is kept for these alone, as on the
    /// desktop.
    names: Arc<[String]>,
    /// The host's key as approved (`SshParams::known_host`): what the
    /// server says is kept for that key alone.
    host_key: String,
    /// Shared with the other dials for this endpoint until its key is
    /// forgotten or the tailnet settings change.
    generation: Arc<()>,
    /// Whether QUIC may go through the app's own tailnet node
    /// (`SshParams::quic_tailnet`).
    tailnet: bool,
    /// How many of the app's nodes had gone when the one it goes through
    /// was taken (`node_went`): the sign-in's (`signed_in_through`), then
    /// the one QUIC connected through (`open_through_node`); before either,
    /// when the connection began.
    nodes_gone: u64,
    /// The name the sign-in has just reached the host by over the phone's
    /// own network, if it has (`system_lookup`).
    reached: Option<String>,
}

/// Where QUIC may be tried for a connection made with `params`, over the
/// phone's own network: none when it is turned off, the host's key is not
/// approved, or the connection goes through a jump host or runs a command
/// of its own in place of the proxy. The way it goes is told once the
/// sign-in has gone one (`Target::over_system_network`,
/// `Target::through_tailnet`).
pub(crate) fn target(params: &SshParams) -> Option<Target> {
    let base = quic_id(params)?;
    // Signing in needs it: never asked of a host whose key nobody approved.
    let host_key = params.known_host.as_deref().map(str::trim).filter(|key| !key.is_empty())?;
    let mut hosts = vec![params.host.trim().to_string()];
    let others = params.other_addresses.iter().flat_map(|entry| entry.split([',', ' ', '\t', '\n']));
    for (name, _) in others.filter_map(|address| crate::addresses::parse_address(address, params.port)) {
        if !hosts.contains(&name) {
            hosts.push(name);
        }
    }
    let generation = kept().generation_for(&base);
    Some(Target {
        log: ConnectionLog::begin(),
        id: Path::System.id(&base),
        base,
        path: Path::System,
        names: hosts.clone().into(),
        hosts,
        host_key: host_key.to_string(),
        generation,
        tailnet: params.quic_tailnet,
        nodes_gone: crate::tailnet::nodes_gone(),
        reached: None,
    })
}

/// The host `params` dial as what QUIC keeps knows it, `user@host:port`;
/// none for a host with no name.
fn base_id(params: &SshParams) -> Option<String> {
    endpoint_id(&params.host, params.port, &params.user)
}

fn endpoint_id(host: &str, port: u16, user: &str) -> Option<String> {
    let host = host.trim();
    (!host.is_empty()).then(|| format!("{user}@{host}:{port}"))
}

/// `base_id`, where QUIC is tried for the host (`target`).
fn quic_id(params: &SshParams) -> Option<String> {
    if !params.quic || params.jump.is_some() || !params.remote_command.trim().is_empty() {
        return None;
    }
    base_id(params)
}

/// The core gave up on a connection over QUIC to the host `params` dial
/// for want of an answer (`Ended::Unanswered`): QUIC waits for that host
/// from now, the way the connection went, and what its server said goes.
/// The connection's own end, which counts it again -- once, as it changes
/// nothing more -- and says so in the log, comes on its thread: maybe after
/// the dial made next has picked its way, which must not be the way that
/// did not answer.
pub(crate) fn unanswered(params: &SshParams, path: &Path) {
    // The settings may have changed since this dial opened. Its path
    // belongs to this link, even if another link reached the same host.
    let Some(base) = base_id(params) else {
        return;
    };
    let mut kept = kept();
    kept.tickets.retain(|ticket| ticket.base != base || ticket.path != *path);
    note_failure(&mut kept.retry, &path.id(&base), Instant::now());
}

/// When QUIC may be tried again for a host it failed for, and how long
/// that was after the failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Retry {
    after: Instant,
    backoff: Duration,
    failures: u32,
}

/// What a host's server said last time, for a reconnect without SSH: one
/// for each host, the way its last connection went.
#[derive(Clone)]
struct Ticket {
    /// The host it was said for (`Target::base`), and the way.
    base: String,
    path: Path,
    /// The host's names and addresses (`Target::names`), and its key as
    /// approved (`Target::host_key`), when it was said.
    names: Arc<[String]>,
    host_key: String,
    /// The client key admitted by this server over SSH. Its lifetime and
    /// scope are exactly those of the ticket, including on fast reconnects.
    identity: Identity,
    server_key: Vec<u8>,
    addresses: Vec<SocketAddr>,
    idle_lifetime: Duration,
    /// Until when the server keeps the phone's key, counted from about
    /// when the last connection with it ended; none while one is open.
    /// Wall-clock time: a phone asleep does not count its sleep in
    /// `Instant`, and the server does.
    good_until: Option<SystemTime>,
    /// The CLI on the host the connection was asked for with, for the
    /// channels beside a reconnect that does not ask for it again.
    cli: Cli,
    /// The round trip to the server, as the last connection had it.
    rtt: Duration,
}

impl Ticket {
    /// Whether it was said for the host as `target` has it: by the same
    /// names and addresses, under the same key.
    fn is_of_host(&self, target: &Target) -> bool {
        self.base == target.base && self.names == target.names && self.host_key == target.host_key
    }

    /// Whether it was said for `target`, the way `target` goes.
    fn is_for(&self, target: &Target) -> bool {
        self.path == target.path && self.is_of_host(target)
    }

    /// How long a reconnect with it goes alone (`REDIAL_HEAD_START_MARGIN`).
    fn head_start(&self) -> Duration {
        self.rtt
            .saturating_mul(3)
            .saturating_add(REDIAL_HEAD_START_MARGIN)
            .clamp(HEAD_START, REDIAL_TIMEOUT)
    }
}

/// Reconnect tickets, recent failures on each path and dials in flight.
struct Kept {
    tickets: Vec<Ticket>,
    retry: Vec<(String, Retry)>,
    /// A token for each endpoint with live targets. Removing it revokes
    /// every outstanding dial for that endpoint, including late answers.
    generations: Vec<(String, Arc<()>)>,
}

impl Kept {
    fn generation_for(&mut self, base: &str) -> Arc<()> {
        // Tickets can outlive every dial. Only live dials need a token.
        self.generations.retain(|(_, token)| Arc::strong_count(token) > 1);
        if let Some((_, token)) = self.generations.iter().find(|(host, _)| host == base) {
            return Arc::clone(token);
        }
        let token = Arc::new(());
        self.generations.push((base.to_owned(), Arc::clone(&token)));
        token
    }

    fn current(&self, target: &Target) -> bool {
        self.generations.iter().any(|(_, token)| Arc::ptr_eq(token, &target.generation))
    }
}

static KEPT: Mutex<Kept> = Mutex::new(Kept {
    tickets: Vec::new(),
    retry: Vec::new(),
    generations: Vec::new(),
});

/// What the lock guards is whole after any one statement.
fn kept() -> MutexGuard<'static, Kept> {
    KEPT.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether QUIC may be tried for host `id` at `now`.
fn may_try_at(hosts: &[(String, Retry)], id: &str, now: Instant) -> bool {
    hosts.iter().find(|(host, _)| host == id).is_none_or(|(_, retry)| now >= retry.after)
}

/// Returns the wait and the retry number for this host. The wait
/// doubles once the previous one is over.
/// A failure while it waits -- another connection's, that started before
/// -- changes nothing. Past `HOSTS_KEPT` hosts, the one to be tried soonest
/// is forgotten.
fn note_failure(hosts: &mut Vec<(String, Retry)>, id: &str, now: Instant) -> (Duration, u32) {
    if let Some((_, retry)) = hosts.iter_mut().find(|(host, _)| host == id) {
        if now < retry.after {
            return (retry.after.saturating_duration_since(now), retry.failures);
        }
        retry.backoff = retry.backoff.saturating_mul(2).min(BACKOFF_MOST);
        retry.after = now + retry.backoff;
        retry.failures = retry.failures.saturating_add(1);
        return (retry.backoff, retry.failures);
    }
    if hosts.len() >= HOSTS_KEPT {
        if let Some(soonest) = hosts.iter().enumerate().min_by_key(|(_, (_, retry))| retry.after).map(|(at, _)| at) {
            hosts.swap_remove(soonest);
        }
    }
    hosts.push((
        id.to_string(),
        Retry {
            after: now + BACKOFF_FIRST,
            backoff: BACKOFF_FIRST,
            failures: 1,
        },
    ));
    (BACKOFF_FIRST, 1)
}

impl Target {
    /// The way it goes.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// The same host, QUIC to go over the phone's own network, at those of
    /// its names that the app's own tailnet node does not have
    /// (`tailnet::routes_through_node`): the network's DNS server is not
    /// asked about a name of the tailnet's, nor a datagram sent to one of
    /// its machines by the phone's own network. None when no name is left.
    pub(crate) fn over_system_network(&self) -> Option<Target> {
        let hosts: Vec<String> = self
            .hosts
            .iter()
            .filter(|host| !crate::tailnet::routes_through_node(host))
            .cloned()
            .collect();
        if hosts.is_empty() {
            return None;
        }
        Some(self.going(Path::System, hosts))
    }

    /// The same host, QUIC to go through the app's own tailnet node to the
    /// machine it has by `host`, the name the sign-in reached it by: none
    /// unless the person lets QUIC go so (`SshParams::quic_tailnet`).
    pub(crate) fn through_tailnet(&self, host: &str) -> Option<Target> {
        let host = host.trim().to_string();
        if !self.tailnet || host.is_empty() || !self.hosts.contains(&host) {
            return None;
        }
        Some(self.going(Path::Tailnet { host: host.clone() }, vec![host]))
    }

    fn going(&self, path: Path, hosts: Vec<String>) -> Target {
        Target {
            id: path.id(&self.base),
            path,
            hosts,
            ..self.clone()
        }
    }

    /// The same, the sign-in having gone through the node taken when
    /// `nodes_gone` of them had gone (`tailnet::dial`).
    pub(crate) fn signed_in_through(self, nodes_gone: u64) -> Target {
        Target { nodes_gone, ..self }
    }

    /// The same, the sign-in having just reached the host by `name` over
    /// the phone's own network.
    pub(crate) fn reached_by(self, name: &str) -> Target {
        Target {
            reached: Some(name.trim().to_string()),
            ..self
        }
    }

    /// Whether the app's own node it goes through went -- stopped, or made
    /// anew -- since it was taken: what failed or ended meanwhile went with
    /// the node, and says nothing of QUIC.
    pub(crate) fn node_went(&self) -> bool {
        matches!(self.path, Path::Tailnet { .. }) && crate::tailnet::nodes_gone() != self.nodes_gone
    }

    /// Whether QUIC may be tried for this host now, this way: not while it
    /// waits after failing.
    pub(crate) fn may_try(&self) -> bool {
        may_try_at(&kept().retry, &self.id, Instant::now())
    }

    /// QUIC failed for this host, this way: it waits a while, and what its
    /// server said is no good any more. It waits whatever changed since the
    /// dial began -- QUIC failed all the same -- but what was said goes only
    /// where nothing did: a ticket kept since is a later sign-in's.
    pub(crate) fn failed(&self, why: &'static str) {
        crate::performance::network::note(|s| s.quic_failed(why));
        let mut kept = kept();
        if kept.current(self) {
            kept.tickets.retain(|ticket| !ticket.is_for(self));
        }
        let (wait, failures) = note_failure(&mut kept.retry, &self.id, Instant::now());
        drop(kept);
        self.log.failed(why, failures, wait);
    }

    /// QUIC was asked for, or dialled, and did not connect, for `why`: it
    /// has failed (`failed`), unless the node went meanwhile (`node_went`)
    /// -- the host may be asked, and dialled, through the one in its place
    /// at once, as SSH goes through it.
    pub(crate) fn not_connected(&self, why: &'static str) {
        if self.node_went() {
            crate::performance::network::note(|s| s.quic_failed("the tailnet's node stopped"));
            log::info!("{}: {why}, as the tailnet's node went; QUIC may be tried again", self.log);
            return;
        }
        self.failed(why);
    }

    /// A connection that worked: the failures before it are forgotten,
    /// unless one came after it started, another connection's.
    fn succeeded(&self, kept: &mut Kept, started: Instant) {
        kept.retry.retain(|(host, retry)| *host != self.id || retry.after > started);
    }

    /// The host's server is asked again over SSH: what it said before goes,
    /// whichever way it was said and whatever it answers -- if it answers
    /// no mux server, there is none left to reconnect to.
    pub(crate) fn asked_again(&self) {
        let mut kept = kept();
        if kept.current(self) {
            kept.tickets.retain(|ticket| ticket.base != self.base);
        }
    }

    /// The names it goes by, for tests.
    #[cfg(all(test, unix))]
    pub(crate) fn hosts(&self) -> &[String] {
        &self.hosts
    }
}

/// Whether QUIC over the phone's own network may send to `ip`: not to an
/// address the app's own tailnet node has (`tailnet::routes_through_node`).
pub(crate) fn by_system_network(ip: &IpAddr) -> bool {
    !crate::tailnet::routes_through_node(&ip.to_string())
}

/// The app's own tailnet changed -- the node, or whether the tailnet's
/// machines go through it or through the Tailscale app: a host may be
/// reached another way now, so nothing a reconnect would dial at once is
/// kept, nor what a dial under way learns; and a reconnect dialling by it
/// already carries nothing (`Redial::dial`).
pub(crate) fn tailnet_changed() {
    let mut kept = kept();
    kept.tickets.clear();
    kept.generations.clear();
}

/// The host's key, as `params` held it, was forgotten: what its server said
/// goes, whatever QUIC was set to, and so does what a dial under way learns
/// -- the same key approved again brings none of it back. A reconnect
/// dialling by it already carries nothing (`Redial::dial`).
pub(crate) fn forget(params: &SshParams) {
    forget_endpoint(&params.host, params.port, &params.user);
}

pub(crate) fn forget_endpoint(host: &str, port: u16, user: &str) {
    let Some(base) = endpoint_id(host, port, user) else {
        return;
    };
    let mut kept = kept();
    kept.tickets.retain(|ticket| ticket.base != base);
    kept.generations.retain(|(host, _)| *host != base);
}

/// A connection to the host `params` dial begins with no key of the
/// host's approved: one forgotten where the core was not told -- the host
/// list, with no connection open -- is forgotten here too (`forget`), so
/// that the same key approved again brings back nothing said under it.
pub(crate) fn unapproved(params: &SshParams) {
    if params.known_host.as_deref().map(str::trim).is_none_or(str::is_empty) {
        forget(params);
    }
}

/// The command that asks the host's mux server, through its CLI `cli`, to
/// let `identity` in over QUIC, starting the server where one may be
/// (`Cli::mux`).
pub(crate) fn creds_command(cli: &Cli, identity: &Identity) -> String {
    // Hex, so nothing in it means anything to a shell.
    let key: String = identity.public_key().iter().map(|byte| format!("{byte:02x}")).collect();
    cli.mux(&format!("quic-creds --client-key {key}"))
}

/// The host's ThinkTerm found no mux server to ask.
#[derive(Debug)]
pub(crate) struct NoMuxServer;

impl std::fmt::Display for NoMuxServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the host's mux server is not running")
    }
}

impl std::error::Error for NoMuxServer {}

/// What a host's server said over SSH, checked: where to find it, the key
/// it answers with, and how long it keeps the phone's.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Asked {
    pub(crate) server_key: Vec<u8>,
    pub(crate) server: SocketAddr,
    pub(crate) idle_lifetime: Duration,
}

impl std::fmt::Debug for Asked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Asked").finish_non_exhaustive()
    }
}

/// Only the protocol response, the exit status and whether the command said
/// there is `no_server` tell us how to proceed: PowerShell on a Windows host
/// hands on a status of its own.
pub(crate) fn read_creds(out: &[u8], status: Option<u32>, no_server: bool) -> Result<Asked> {
    let mut buffer = out.to_vec();
    if let Ok(Some(decoded)) = Pdu::stream_decode(&mut buffer) {
        return match decoded.pdu {
            Pdu::GetQuicCredsResponse(creds) => Ok(Asked {
                server: thinkterm_quic::server_address(&creds.server_key, &creds.address, creds.port)?,
                server_key: creds.server_key,
                idle_lifetime: Duration::from_secs(creds.idle_lifetime_secs).min(TICKET_MOST),
            }),
            other => Err(anyhow!("the host answered for QUIC with {}", other.pdu_name())),
        };
    }
    Err(match status {
        _ if no_server => anyhow::Error::new(NoMuxServer),
        Some(CLI_SERVER_UNREACHABLE) => anyhow::Error::new(NoMuxServer),
        _ => anyhow!("QUIC credentials unavailable"),
    })
}

/// Whether what failed was finding the host's mux server at all, which
/// says nothing about QUIC.
pub(crate) fn no_mux_server(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| cause.is::<NoMuxServer>())
}

/// Connects to the server at `addresses` and opens the protocol's stream,
/// all by `deadline`.
async fn open(identity: &Identity, server_key: &[u8], addresses: &[SocketAddr], deadline: Instant) -> Result<(QuicStream, Dialed)> {
    let timeout = time_left(deadline)?;
    let dialed = thinkterm_quic::dial(identity, server_key, addresses, timeout).await?;
    open_stream(dialed, deadline).await
}

/// The time left until `deadline`; none left is a timeout.
fn time_left(deadline: Instant) -> Result<Duration> {
    let timeout = deadline.saturating_duration_since(Instant::now());
    anyhow::ensure!(!timeout.is_zero(), std::io::Error::from(std::io::ErrorKind::TimedOut));
    Ok(timeout)
}

/// Connects to the server at `at` through the app's own tailnet node, to
/// the machine it has by `host`, and opens the protocol's stream, all by
/// `deadline`: the datagrams go through the node to `at` alone, once the
/// node has `host` at that very address (`tailnet::datagrams`), and never
/// by the phone's own network. A node that goes takes the connection with
/// it (`thinkterm_quic::end_with`): beside the connection, how many had
/// gone when this one was taken (`Target::nodes_gone`).
async fn open_through_node(
    identity: &Identity,
    server_key: &[u8],
    host: &str,
    at: SocketAddr,
    deadline: Instant,
) -> Result<((QuicStream, Dialed), u64)> {
    let through = crate::tailnet::datagrams(host, at, time_left(deadline)?).await?;
    let relay = thinkterm_quic::Relay::start(through.carrier, through.local, Some(at))
        .context("relaying QUIC through the tailnet")?;
    let dialed = thinkterm_quic::dial_through(identity, server_key, relay, at, time_left(deadline)?).await?;
    Ok((open_stream(dialed, deadline).await?, through.nodes_gone))
}

/// Opens the protocol's stream on `dialed` by `deadline`.
async fn open_stream(dialed: Dialed, deadline: Instant) -> Result<(QuicStream, Dialed)> {
    // A peer can finish the handshake and never let a stream open: that
    // shares the dial's time, so that SSH still carries it.
    match tokio::time::timeout_at(deadline.into(), dialed.open_stream()).await {
        Ok(Ok(stream)) => Ok((stream, dialed)),
        Ok(Err(err)) => {
            dialed.close();
            Err(err)
        }
        Err(_) => {
            dialed.close();
            Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into())
        }
    }
}

/// A connection over QUIC that carries the protocol, and what it is
/// counted as for its host.
pub(crate) struct Carried {
    pub(crate) stream: QuicStream,
    pub(crate) dialed: Dialed,
    pub(crate) target: Target,
    /// The CLI on the host, for the channels beside it.
    pub(crate) cli: Cli,
    /// When it was made, before the core hears it is connected: a handshake
    /// the core times from then and gives up on after `SHORT_SESSION` finds
    /// it lasted, so one the server never answered on counts against QUIC
    /// (`ended`).
    pub(crate) began: Began,
}

/// A reconnect without SSH: the key and what the server said last time.
pub(crate) struct Redial {
    identity: Identity,
    server_key: Vec<u8>,
    addresses: Vec<SocketAddr>,
    cli: Cli,
    /// How long it goes alone once signed in over SSH beside it
    /// (`Ticket::head_start`).
    pub(crate) head_start: Duration,
    /// The host, the way it went last time.
    target: Target,
}

/// What the server for `target` said last time, if it may be dialed with
/// now: kept, the way the last connection went and that way still is --
/// through the app's own tailnet node only where the person lets it and
/// the node has the host -- for the host's addresses and its key as approved
/// now, not past the time the server keeps the app's key, and QUIC not
/// waiting after failing for the host that way. What is no good any more
/// goes: an address taken off the host is not dialed again.
pub(crate) fn redial(target: &Target) -> Option<Redial> {
    let mut kept = kept();
    // A stale dial must not consume or remove a later sign-in's ticket.
    if !kept.current(target) {
        return None;
    }
    let at = kept.tickets.iter().position(|ticket| ticket.base == target.base)?;
    let ticket = &kept.tickets[at];
    let going = match &ticket.path {
        Path::System => target.over_system_network().and_then(|going| {
            let addresses: Vec<SocketAddr> =
                ticket.addresses.iter().copied().filter(|address| by_system_network(&address.ip())).collect();
            (!addresses.is_empty()).then_some((going, addresses))
        }),
        Path::Tailnet { host } => target
            .through_tailnet(host)
            .filter(|_| crate::tailnet::can_redial_through_node(host))
            .map(|going| (going, ticket.addresses.clone())),
    };
    let stale = ticket.good_until.is_some_and(|until| SystemTime::now() >= until) || !ticket.is_of_host(target);
    let Some((going, addresses)) = going.filter(|_| !stale) else {
        kept.tickets.remove(at);
        return None;
    };
    if !may_try_at(&kept.retry, &going.id, Instant::now()) {
        return None;
    }
    let ticket = &kept.tickets[at];
    Some(Redial {
        identity: ticket.identity.clone(),
        server_key: ticket.server_key.clone(),
        addresses,
        cli: ticket.cli.clone(),
        head_start: ticket.head_start(),
        target: going,
    })
}

impl Redial {
    /// The host it dials, the way it goes.
    pub(crate) fn target(&self) -> &Target {
        &self.target
    }

    /// Where it dials, for tests.
    #[cfg(all(test, unix))]
    pub(crate) fn addresses(&self) -> &[SocketAddr] {
        &self.addresses
    }

    /// Dials the server it is for, the way it went last time, within
    /// `REDIAL_TIMEOUT`. A server that turned it away, or answered with
    /// another key, is asked again over SSH next time; one that did not
    /// answer is kept: the network, or the node, may not be up yet. What it
    /// dials by may be forgotten meanwhile, with the host's key (`forget`)
    /// or as the tailnet changed: it is no connection then, answered or not.
    pub(crate) async fn dial(self) -> Result<Carried> {
        let deadline = Instant::now() + REDIAL_TIMEOUT;
        let Redial {
            identity,
            server_key,
            addresses,
            cli,
            mut target,
            ..
        } = self;
        let opened = match (&target.path, addresses.first()) {
            (Path::Tailnet { host }, Some(at)) => {
                let opened = open_through_node(&identity, &server_key, host, *at, deadline).await;
                opened.map(|(opened, nodes_gone)| {
                    target.nodes_gone = nodes_gone;
                    opened
                })
            }
            (Path::Tailnet { .. }, None) => Err(anyhow!("no address of the host to try QUIC at")),
            (Path::System, _) => open(&identity, &server_key, &addresses, deadline).await,
        };
        match opened {
            Ok((stream, dialed)) => {
                if !connected(&target, &dialed) {
                    dialed.close();
                    let reason = "what the host had said was forgotten meanwhile";
                    crate::performance::network::note(|s| s.quic_failed(reason));
                    log::info!("{}: {reason}; trying SSH", target.log);
                    return Err(anyhow!(reason));
                }
                target.log.connected("reconnected without SSH", dialed.rtt());
                Ok(Carried {
                    stream,
                    dialed,
                    target,
                    cli,
                    began: Began::now(),
                })
            }
            Err(err) => {
                let reason = failure_kind(&err);
                crate::performance::network::note(|s| s.quic_failed(reason));
                log::info!("{}: reconnect failed: {reason}; trying SSH", target.log);
                if thinkterm_quic::refused(&err) {
                    let mut kept = kept();
                    if kept.current(&target) {
                        kept.tickets.retain(|ticket| !ticket.is_for(&target));
                    }
                }
                Err(err)
            }
        }
    }
}

/// A connection with what was kept for `target` is open, `dialed`: its time
/// counts from when it ends. Not one with what was forgotten since it was
/// dialled (`Kept::current`): false.
fn connected(target: &Target, dialed: &Dialed) -> bool {
    let mut kept = kept();
    if !kept.current(target) {
        return false;
    }
    if let Some(ticket) = kept.tickets.iter_mut().find(|ticket| ticket.is_for(target)) {
        ticket.good_until = None;
        ticket.rtt = dialed.rtt();
    }
    true
}

/// The node may have learned a peer while SSH was getting credentials.
/// Check when the lookup is first polled, before handing a name to DNS --
/// and not before the node can say (`tailnet::settled`): one coming in, or
/// made anew, has no machine list yet, and a short name of the tailnet's
/// would go to the network's DNS server. The lookups' own time bounds the
/// wait (`dial`). The name the sign-in has just `reached` the host by over
/// that network is not waited for: its DNS server has had it already, and
/// a host that is not the tailnet's would lose QUIC to a node made anew.
pub(crate) async fn system_lookup(host: &str, port: u16, reached: Option<&str>) -> std::io::Result<Vec<SocketAddr>> {
    let through_node = match crate::tailnet::node_says(host) {
        None if reached == Some(host) && host.parse::<IpAddr>().is_err() => false,
        None => crate::tailnet::settled(host).await,
        Some(through) => through,
    };
    if through_node {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    tokio::net::lookup_host((host, port)).await.map(Iterator::collect)
}

/// Connects to the server `asked` names for `target`, as signed in over
/// SSH with `identity` through its CLI `cli`, within `DIAL_TIMEOUT`. Over the
/// phone's own network, at the host's own addresses, looked up here, where
/// the server said first if it is one of them (`thinkterm_quic::candidates`),
/// and none the app's own tailnet node has. Through the node, where the
/// server said and nowhere else, once the node has the host there: nothing
/// is looked up by the system's resolver. Owns what it is given, so that it
/// may be left to end by itself once SSH got there first.
pub(crate) async fn dial(
    identity: Identity,
    asked: Asked,
    mut target: Target,
    cli: Cli,
) -> Result<Carried> {
    let deadline = Instant::now() + DIAL_TIMEOUT;
    let ((stream, dialed), addresses) = match &target.path {
        Path::Tailnet { host } => {
            let (opened, nodes_gone) = open_through_node(&identity, &asked.server_key, host, asked.server, deadline).await?;
            target.nodes_gone = nodes_gone;
            (opened, vec![asked.server])
        }
        Path::System => {
            let port = asked.server.port();
            let lookups = target.hosts.iter().map(|host| system_lookup(host, port, target.reached.as_deref()));
            let resolve_by = tokio::time::Instant::from_std(deadline.min(Instant::now() + RESOLVE_TIMEOUT));
            thinkterm_quic::dial_as_resolved(
                lookups,
                tokio::time::sleep_until(resolve_by),
                asked.server,
                by_system_network,
                |addresses| {
                    let (identity, server_key) = (&identity, &asked.server_key);
                    async move { open(identity, server_key, &addresses, deadline).await }
                },
            )
            .await?
        }
    };
    target.log.connected("connected", dialed.rtt());
    // The one that answered first, then the rest.
    let mut kept_addresses = vec![dialed.remote_address()];
    kept_addresses.extend(addresses.into_iter().filter(|a| *a != dialed.remote_address()));
    let ticket = Ticket {
        base: target.base.clone(),
        path: target.path.clone(),
        names: target.names.clone(),
        host_key: target.host_key.clone(),
        identity,
        server_key: asked.server_key,
        addresses: kept_addresses,
        idle_lifetime: asked.idle_lifetime,
        good_until: None,
        cli: cli.clone(),
        rtt: dialed.rtt(),
    };
    let mut kept = kept();
    // Kept unless the tailnet changed, or the host's key was forgotten,
    // since the connection began.
    if kept.current(&target) {
        kept.tickets.retain(|kept| kept.base != ticket.base);
        if kept.tickets.len() >= HOSTS_KEPT {
            kept.tickets.remove(0);
        }
        kept.tickets.push(ticket);
    }
    drop(kept);
    Ok(Carried {
        stream,
        dialed,
        target,
        cli,
        began: Began::now(),
    })
}

/// A connection made after SSH got there first: closed, and what its
/// server said kept, counted from now.
pub(crate) fn let_go(carried: &Carried) {
    carried.dialed.close();
    let mut kept = kept();
    if !kept.current(&carried.target) {
        return;
    }
    if let Some(ticket) = kept.tickets.iter_mut().find(|ticket| ticket.is_for(&carried.target)) {
        ticket.good_until = Some(SystemTime::now() + ticket.idle_lifetime.saturating_sub(TICKET_MARGIN));
        ticket.rtt = carried.dialed.rtt();
    }
}

/// How a connection over QUIC came to its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ended {
    /// Let go of: the core closed it, or the app's own node it went
    /// through went (`ended`).
    LetGo,
    /// Let go of by the core because the server did not answer on it in
    /// time (`ssh::Out::Unanswered`): QUIC failed, whatever came on it
    /// before -- pings say a server is there, not that it answers.
    Unanswered,
    /// Found gone by a look taken as the phone's network changed or the
    /// phone woke (`Out::Probe`): what took it was that, not QUIC.
    Probed,
    /// Lost, closed by the server, or its stream ended.
    Lost,
}

/// Retires a connection that carried the protocol for `target` since
/// `started`, as it `ended`; `answered` when the server sent anything on
/// it.
///
/// How it ended says what is left of what the server said: a server that
/// went away or forgot the key took it with it, and one that turned QUIC
/// off is left alone for a while. QUIC failing has SSH carry this host's
/// connections for a while: a connection that ended by itself before the
/// server answered on it or as soon as it began, one the server never
/// answered on that was let go of after a long wait or found gone, and one
/// let go of because the server did not answer on it in time, whatever
/// else came on it (`Unanswered`). One let go of soon, or found gone after
/// it carried something, says nothing against QUIC. Otherwise the server
/// keeps the key for its idle lifetime, from when the connection ended for
/// it: no sooner than the phone last heard from it.
pub(crate) fn ended(target: &Target, dialed: &Dialed, started: Began, answered: bool, how: Ended) {
    // One the app's own node took with it -- made anew on the phone's new
    // network, say -- was let go of with the node, and neither lost by QUIC
    // nor ended by the server: maybe before the server had the time to
    // answer on it.
    let how = match how {
        Ended::Lost | Ended::Probed if target.node_went() => Ended::LetGo,
        how => how,
    };
    let closed_with = dialed.close_reason().as_ref().and_then(thinkterm_quic::closed_by_peer_with);
    let lasted = started.lasted(SHORT_SESSION);
    // Until a surface or a list supplies a viewport, attach can be waiting
    // on us. The server retires connections on which it sees no streams.
    // A normal goodbye then says nothing about its ability to answer.
    let retired_unused = how == Ended::Lost
        && lasted
        && !answered
        && closed_with == Some(thinkterm_quic::CLOSE_DONE)
        && dialed.stream_progress().0 == 0;
    if retired_unused {
        crate::performance::network::note(|s| s.quic_retired());
    }
    let (heard, rtt) = (dialed.last_heard(), dialed.rtt());
    dialed.close();
    let failed = match how {
        Ended::LetGo => !answered && lasted,
        Ended::Unanswered => true,
        Ended::Probed => !answered,
        Ended::Lost => !retired_unused && (!answered || !lasted),
    };
    let mut kept = kept();
    // How QUIC did counts whatever changed since the connection began;
    // what its server said is touched only where nothing did: a ticket
    // kept since is a later sign-in's (`Kept::current`).
    let current = kept.current(target);
    if answered && lasted && !failed {
        target.succeeded(&mut kept, started.at);
    }
    let why = match closed_with {
        Some(thinkterm_quic::CLOSE_TURNED_OFF) => Some("the host stopped taking QUIC"),
        // The server went, or forgot the app's key: what it said goes,
        // whichever way it was said, as when it is asked again.
        Some(thinkterm_quic::CLOSE_GOING_AWAY | thinkterm_quic::CLOSE_REFUSED) => {
            if current {
                kept.tickets.retain(|ticket| ticket.base != target.base);
            }
            None
        }
        _ if failed => Some(match (how, answered) {
            (Ended::Unanswered, _) => "the host's mux server did not answer over it in time",
            (_, true) => "the connection over it ended as soon as it began",
            (_, false) => "the host's mux server never answered over it",
        }),
        _ => {
            if let Some(ticket) = kept.tickets.iter_mut().find(|ticket| current && ticket.is_for(target)) {
                let heard = heard.unwrap_or_else(SystemTime::now);
                ticket.good_until = Some(heard + ticket.idle_lifetime.saturating_sub(TICKET_MARGIN));
                ticket.rtt = rtt;
            }
            None
        }
    };
    drop(kept);
    if let Some(why) = why {
        target.failed(why);
    }
}

/// One test at a time where what QUIC keeps is used: it is the whole
/// app's. Each starts with nothing kept.
#[cfg(test)]
pub(crate) fn one_at_a_time() -> MutexGuard<'static, ()> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let guard = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    // Nor with the tailnet's machines left on the system's network by a
    // test that failed before it put them back. Before `kept`: the switch
    // clears it (`tailnet_changed`).
    crate::tailnet::tailnet_use_system_network(false);
    let mut kept = kept();
    kept.tickets.clear();
    kept.retry.clear();
    kept.generations.clear();
    guard
}

/// Whether a ticket is kept for `target`, for tests.
#[cfg(test)]
pub(crate) fn has_ticket(target: &Target) -> bool {
    kept().tickets.iter().any(|ticket| ticket.is_for(target))
}

/// Keeps what a server with `server_key` at `addresses` would have said for
/// `target`, the way it goes and under its host key, for tests.
#[cfg(test)]
pub(crate) fn keep_a_ticket(target: &Target, server_key: &[u8], addresses: &[SocketAddr]) -> Identity {
    let identity = Identity::generate().unwrap();
    kept().tickets.push(Ticket {
        base: target.base.clone(),
        path: target.path.clone(),
        names: target.names.clone(),
        host_key: target.host_key.clone(),
        identity: identity.clone(),
        server_key: server_key.to_vec(),
        addresses: addresses.to_vec(),
        idle_lifetime: Duration::from_secs(60 * 60),
        good_until: None,
        cli: Cli::At("/opt/tt/bin/thinkterm".into()),
        rtt: Duration::ZERO,
    });
    identity
}

/// Sets the round trip kept for `target`, the way it goes, as if its last
/// connection had it, for tests: a reconnect's head start follows it.
#[cfg(all(test, unix))]
pub(crate) fn set_ticket_rtt(target: &Target, rtt: Duration) {
    for ticket in kept().tickets.iter_mut().filter(|ticket| ticket.is_for(target)) {
        ticket.rtt = rtt;
    }
}

/// The failures counted for `target` in a row, for tests.
#[cfg(test)]
pub(crate) fn failures(target: &Target) -> u32 {
    kept().retry.iter().find(|(id, _)| *id == target.id).map_or(0, |(_, retry)| retry.failures)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ssh::{Auth, JumpParams};

    fn params() -> SshParams {
        SshParams {
            request_id: "test".into(),
            host: "box.example".into(),
            port: 22,
            other_addresses: vec!["192.0.2.7, host.lan:2222".into(), "[2001:db8::7]:22".into()],
            user: "someone".into(),
            auth: Auth::Password(String::new()),
            known_host: Some("SHA256:test".into()),
            remote_command: String::new(),
            keepalive_secs: 30,
            jump: None,
            quic: true,
            quic_tailnet: false,
        }
    }

    #[test]
    fn connection_debug_output_omits_addresses_and_secrets() {
        let mut host = params();
        host.auth = Auth::KeyPem {
            pem: "test private key".into(),
            passphrase: Some("test passphrase".into()),
        };
        host.known_host = Some("test fingerprint".into());
        assert_eq!(format!("{:?}", host.auth), "Auth(..)");
        assert_eq!(format!("{host:?}"), "SshParams { quic: true, quic_tailnet: false, .. }");
    }

    #[test]
    fn a_host_is_tried_at_its_names_unless_something_keeps_it_on_ssh() {
        let target = target(&params()).unwrap();
        assert_eq!(target.id, "someone@box.example:22");
        assert_eq!(target.hosts, ["box.example", "192.0.2.7", "host.lan", "2001:db8::7"]);
        let off = SshParams { quic: false, ..params() };
        assert!(super::target(&off).is_none());
        let command = SshParams { remote_command: "/opt/thinkterm cli proxy".into(), ..params() };
        assert!(super::target(&command).is_none());
        let jump = SshParams {
            jump: Some(JumpParams {
                host: "gate.example".into(),
                port: 22,
                other_addresses: Vec::new(),
                user: "someone".into(),
                auth: Auth::Password(String::new()),
                known_host: None,
            }),
            ..params()
        };
        assert!(super::target(&jump).is_none());
        // Nor without the host's key approved: the sign-in stops at it.
        for known_host in [None, Some(String::new()), Some("  ".into())] {
            assert!(super::target(&SshParams { known_host, ..params() }).is_none());
        }
    }

    /// Over the phone's network and through the app's own tailnet node, a
    /// host is two to QUIC, as on the desktop: each way waits after failing
    /// on its own. Through the node only where the person lets QUIC go so.
    #[test]
    fn each_way_to_a_host_waits_on_its_own() {
        let _one = one_at_a_time();
        assert!(target(&params()).unwrap().through_tailnet("box.example").is_none());
        let over = target(&SshParams { quic_tailnet: true, ..params() }).unwrap();
        let through = over.through_tailnet("box.example").unwrap();
        assert_eq!(over.id, "someone@box.example:22");
        assert_eq!(through.id, "tailnet:someone@box.example:22");
        assert_eq!(through.hosts, ["box.example"]);
        through.failed("timed out");
        assert!(!through.may_try());
        assert!(over.may_try());
        over.failed("timed out");
        assert_eq!((failures(&over), failures(&through)), (1, 1));
    }

    /// What the server said is for the host's key as it was approved then:
    /// another key approved since, or the key forgotten, and it goes -- the
    /// same key approved again brings none of it back, nor does a dial that
    /// was under way. Forgotten whatever QUIC was set to.
    #[test]
    fn what_the_server_said_goes_with_the_host_key_it_was_said_under() {
        let _one = one_at_a_time();
        let target = target(&params()).unwrap();
        kept().tickets.push(ticket(&target, Duration::ZERO));
        assert!(redial(&target).is_some());
        let other = super::target(&SshParams { known_host: Some("SHA256:other".into()), ..params() }).unwrap();
        assert!(redial(&other).is_none());
        assert!(!has_ticket(&target), "another key's ticket goes");

        kept().tickets.push(ticket(&target, Duration::ZERO));
        let under_way = super::target(&params()).unwrap();
        forget(&SshParams { quic: false, ..params() });
        assert!(!has_ticket(&target));
        // A stale dial cannot consume or delete a ticket from a new sign-in.
        let fresh = super::target(&params()).unwrap();
        kept().tickets.push(ticket(&fresh, Duration::ZERO));
        assert!(redial(&under_way).is_none());
        assert!(redial(&fresh).is_some());
        // Another host's stays.
        let elsewhere = super::target(&SshParams { host: "other.example".into(), ..params() }).unwrap();
        kept().tickets.push(ticket(&elsewhere, Duration::ZERO));
        forget(&params());
        // The other dial was already under way when this host was forgotten.
        assert!(redial(&elsewhere).is_some());
    }

    /// What the server said is for the host's addresses as they were then:
    /// with one taken off, a reconnect would still go by it, and with one
    /// added it would not know of it.
    #[test]
    fn what_the_server_said_goes_once_the_host_s_addresses_are_edited() {
        let _one = one_at_a_time();
        let host = |others: &str| target(&SshParams { other_addresses: vec![others.into()], ..params() }).unwrap();
        let before = host("192.0.2.7, host.lan:2222");
        kept().tickets.push(ticket(&before, Duration::ZERO));
        // The same ones, written otherwise.
        assert!(redial(&host(" 192.0.2.7:22,host.lan ")).is_some());
        for others in ["host.lan", "192.0.2.7, host.lan, 192.0.2.8", ""] {
            assert!(redial(&host(others)).is_none(), "{others:?}");
            assert!(!has_ticket(&before), "{others:?}");
            kept().tickets.push(ticket(&before, Duration::ZERO));
        }
    }

    /// A key forgotten where the core was not told -- the host list, with
    /// no connection open -- reaches it as a connection that begins with
    /// none approved: what was said under the key goes then, and the same
    /// key approved again brings none of it back. A connection under an
    /// approved key keeps it.
    #[test]
    fn a_connection_with_no_key_approved_forgets_what_was_said_under_the_last() {
        let _one = one_at_a_time();
        let approved = target(&params()).unwrap();
        kept().tickets.push(ticket(&approved, Duration::ZERO));
        unapproved(&params());
        assert!(has_ticket(&approved), "approved: kept");
        for known_host in [None, Some(" ".to_string())] {
            unapproved(&SshParams { known_host: known_host.clone(), ..params() });
            assert!(!has_ticket(&approved), "{known_host:?}");
            assert!(redial(&target(&params()).unwrap()).is_none(), "{known_host:?}");
            kept().tickets.push(ticket(&approved, Duration::ZERO));
        }
    }

    /// QUIC failing counts however what the dial began under changed since
    /// -- the tailnet, or the host's key forgotten -- so that it waits as it
    /// would have; what a later sign-in keeps stays.
    #[test]
    fn a_failure_counts_whatever_changed_while_the_dial_went_on() {
        let _one = one_at_a_time();
        let changes: [&dyn Fn(); 2] = [&tailnet_changed, &|| forget(&params())];
        for (n, change) in changes.into_iter().enumerate() {
            kept().retry.clear();
            let under_way = target(&params()).unwrap();
            change();
            let fresh = target(&params()).unwrap();
            kept().tickets.push(ticket(&fresh, Duration::ZERO));
            under_way.failed("timed out");
            assert!(!under_way.may_try(), "{n}");
            assert_eq!(failures(&fresh), 1, "{n}");
            assert!(has_ticket(&fresh), "{n}: a later sign-in's");
            kept().tickets.clear();
        }
    }

    /// What failed as the app's own node went says nothing of QUIC through
    /// it, and is not counted; what failed through the node in its place
    /// is, as is what failed over the phone's own network, node or no node.
    #[cfg(unix)]
    #[test]
    fn what_fails_as_the_node_goes_does_not_count_against_quic() {
        let _one = one_at_a_time();
        let _recording = crate::performance::tests::recording_session();
        let report = Arc::new(crate::performance::network::Network::default());
        crate::performance::network::bind_core(report.clone());
        let node = crate::tailnet::stand_in::put_in_place("box", "100.100.1.2".parse().unwrap(), 22);
        let params = SshParams { quic_tailnet: true, ..params() };
        let signed_in = || target(&params).unwrap().through_tailnet("box.example").unwrap();
        let (over, through) = (target(&params).unwrap().over_system_network().unwrap(), signed_in());
        node.restart();
        through.not_connected("timed out");
        assert!(through.may_try());
        assert_eq!(failures(&through), 0);
        // The performance report says what it was.
        let said = report.take(false);
        assert!(said.contains(r#""kind":"quic_failed","detail":"tailnet""#), "{said}");
        // Signed in through the node in its place.
        let through = signed_in();
        through.not_connected("timed out");
        assert!(!through.may_try());
        assert!(over.may_try());
        over.not_connected("timed out");
        assert!(!over.may_try(), "no node carried it");
    }

    /// Given up on for want of an answer, a connection through the node
    /// has QUIC through the node wait, and leaves QUIC over the phone's own
    /// network alone.
    #[test]
    fn a_connection_given_up_on_waits_the_way_it_went() {
        let _one = one_at_a_time();
        let params = SshParams { quic_tailnet: true, ..params() };
        let over = target(&params).unwrap();
        let through = over.through_tailnet("box.example").unwrap();
        kept().tickets.push(ticket(&over, Duration::ZERO));
        unanswered(&params, through.path());
        assert!(!through.may_try());
        assert!(over.may_try());
        assert!(has_ticket(&over));
    }

    #[test]
    fn a_failure_waits_longer_each_time_up_to_the_most() {
        let mut hosts = Vec::new();
        let start = Instant::now();
        assert!(may_try_at(&hosts, "a", start));
        assert_eq!(note_failure(&mut hosts, "a", start), (BACKOFF_FIRST, 1));
        assert!(!may_try_at(&hosts, "a", start + BACKOFF_FIRST / 2));
        assert!(may_try_at(&hosts, "b", start));
        // Another connection's failure while it waits changes nothing.
        assert_eq!(note_failure(&mut hosts, "a", start + BACKOFF_FIRST / 2), (BACKOFF_FIRST / 2, 1));
        let later = start + BACKOFF_FIRST;
        assert!(may_try_at(&hosts, "a", later));
        assert_eq!(note_failure(&mut hosts, "a", later), (BACKOFF_FIRST * 2, 2));
        let mut at = later;
        for _ in 0..12 {
            at += BACKOFF_MOST;
            note_failure(&mut hosts, "a", at);
        }
        assert_eq!(hosts[0].1.backoff, BACKOFF_MOST);
    }

    #[test]
    fn only_so_many_hosts_are_kept_waiting() {
        let mut hosts = Vec::new();
        let start = Instant::now();
        for n in 0..HOSTS_KEPT + 5 {
            note_failure(&mut hosts, &format!("host{n}"), start + Duration::from_secs(n as u64));
        }
        assert_eq!(hosts.len(), HOSTS_KEPT);
        // The ones to be tried soonest went first.
        assert!(may_try_at(&hosts, "host0", start));
        assert!(!may_try_at(&hosts, &format!("host{}", HOSTS_KEPT + 4), start));
    }

    fn creds_pdu(server_key: Vec<u8>, address: &str, port: u16) -> Vec<u8> {
        let mut out = Vec::new();
        Pdu::GetQuicCredsResponse(codec::GetQuicCredsResponse {
            server_key,
            address: address.into(),
            port,
            idle_lifetime_secs: 30 * 24 * 60 * 60,
        })
        .encode(&mut out, 0)
        .unwrap();
        out
    }

    #[test]
    fn what_the_server_says_is_read_and_checked() {
        let key = Identity::generate().unwrap().public_key().to_vec();
        let asked =
            read_creds(&creds_pdu(key.clone(), "192.0.2.7", 60001), Some(0), false).unwrap();
        assert_eq!(asked.server, "192.0.2.7:60001".parse().unwrap());
        assert_eq!(asked.server_key, key);
        // Counted on no longer than a week, whatever the server says.
        assert_eq!(asked.idle_lifetime, TICKET_MOST);
        assert_eq!(format!("{asked:?}"), "Asked { .. }");
        assert!(read_creds(&creds_pdu(vec![1, 2, 3], "192.0.2.7", 60001), None, false).is_err());
        assert!(read_creds(&creds_pdu(key.clone(), "192.0.2.7", 0), None, false).is_err());
        assert!(read_creds(&creds_pdu(key, "box.example", 60001), None, false).is_err());
        // A missing server is told apart without quoting the host.
        let err = read_creds(b"alice@box.example", Some(2), false).unwrap_err();
        assert_eq!(format!("{err:#}"), "QUIC credentials unavailable");
        assert!(!no_mux_server(&err));
        for (status, said) in [(Some(CLI_SERVER_UNREACHABLE), false), (Some(1), true)] {
            assert!(no_mux_server(&read_creds(b"", status, said).unwrap_err()));
        }
    }

    #[test]
    fn the_command_carries_the_key_in_hex_to_the_hosts_cli() {
        let identity = Identity::generate().unwrap();
        let command = creds_command(
            &Cli::At("/home/someone/.local/bin/thinkterm".into()),
            &identity,
        );
        let hex: String = identity
            .public_key()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(
            command,
            format!("exec '/home/someone/.local/bin/thinkterm' cli --prefer-mux quic-creds --client-key {hex}")
        );
        assert_eq!(
            creds_command(&Cli::Named, &identity),
            format!("thinkterm cli --prefer-mux --no-auto-start quic-creds --client-key {hex}")
        );
    }

    /// What a server said for `target`, the way it goes.
    fn ticket(target: &Target, rtt: Duration) -> Ticket {
        let at = match target.path {
            Path::System => "192.0.2.7:60001",
            Path::Tailnet { .. } => "100.100.1.2:60001",
        };
        Ticket {
            base: target.base.clone(),
            path: target.path.clone(),
            names: target.names.clone(),
            host_key: target.host_key.clone(),
            identity: Identity::generate().unwrap(),
            server_key: Identity::generate().unwrap().public_key().to_vec(),
            addresses: vec![at.parse().unwrap()],
            idle_lifetime: Duration::from_secs(60 * 60),
            good_until: None,
            cli: Cli::At("/opt/tt/bin/thinkterm".into()),
            rtt,
        }
    }

    #[test]
    fn a_reconnect_goes_alone_for_three_round_trips_as_the_last_connection_had_them() {
        for (rtt, head_start) in [
            (Duration::from_millis(1), HEAD_START),
            (Duration::from_millis(500), Duration::from_millis(1550)),
            (Duration::from_secs(2), REDIAL_TIMEOUT),
        ] {
            assert_eq!(ticket(&target(&params()).unwrap(), rtt).head_start(), head_start, "{rtt:?}");
        }
    }

    #[test]
    fn what_a_reconnect_would_dial_goes_once_asked_again_or_the_tailnet_changes() {
        let _one = one_at_a_time();
        let target = target(&params()).unwrap();
        kept().tickets.push(ticket(&target, Duration::from_millis(500)));
        let redial = redial(&target).expect("kept");
        assert_eq!(redial.head_start, Duration::from_millis(1550));
        assert_eq!(redial.target().path(), &Path::System);
        target.asked_again();
        assert!(super::redial(&target).is_none());
        kept().tickets.push(ticket(&target, Duration::ZERO));
        let other = super::target(&SshParams { host: "other.example".into(), ..params() }).unwrap();
        kept().tickets.push(ticket(&other, Duration::ZERO));
        tailnet_changed();
        assert!(kept().tickets.is_empty());
        // Nor is what a connection that began before keeps.
        kept().tickets.push(ticket(&target, Duration::ZERO));
        assert!(super::redial(&target).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_name_learned_during_the_credentials_exchange_is_not_looked_up_on_the_system() {
        use futures::FutureExt;

        let _one = one_at_a_time();
        let name = "box";
        let params = SshParams { other_addresses: vec![name.into()], ..params() };
        let routed = target(&params).unwrap().over_system_network().unwrap();
        assert!(routed.hosts.iter().any(|h| h == name));
        let lookups = [None, Some(name)].map(|reached| system_lookup(name, 60001, reached));
        let _node = crate::tailnet::stand_in::put_in_place(name, "100.100.1.2".parse().unwrap(), 22);
        // Nor when the sign-in went by it before.
        for lookup in lookups {
            let blocked = lookup.now_or_never().expect("rejected before the resolver can run");
            assert_eq!(blocked.unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
        }
        let public = system_lookup("192.0.2.7", 60001, None).now_or_never().expect("literal IP");
        assert_eq!(public.unwrap(), ["192.0.2.7:60001".parse::<SocketAddr>().unwrap()]);
    }

    #[cfg(unix)]
    #[test]
    fn a_removed_alternate_cannot_choose_the_tailnet_route_on_reconnect() {
        let _one = one_at_a_time();
        let name = "box.private.ts.net";
        let _node = crate::tailnet::stand_in::put_in_place(name, "100.100.1.2".parse().unwrap(), 22);
        let mut params = SshParams { quic_tailnet: true, other_addresses: vec![name.into()], ..params() };
        let through = target(&params).unwrap().through_tailnet(name).unwrap();
        kept().tickets.push(ticket(&through, Duration::ZERO));
        assert!(redial(&target(&params).unwrap()).is_some());
        params.other_addresses.clear();
        assert!(redial(&target(&params).unwrap()).is_none());
        assert!(!has_ticket(&through));
    }

    /// A reconnect may reuse its previous route only while enabled.
    #[cfg(unix)]
    #[test]
    fn a_reconnect_goes_the_way_the_last_connection_went_while_that_way_is() {
        let _one = one_at_a_time();
        let name = "box.example.ts.net";
        let params = SshParams {
            host: name.into(),
            other_addresses: Vec::new(),
            quic_tailnet: true,
            ..params()
        };
        let through = target(&params).unwrap().through_tailnet(name).unwrap();
        // No node has the host: none through it.
        kept().tickets.push(ticket(&through, Duration::ZERO));
        assert!(redial(&target(&params).unwrap()).is_none());
        assert!(!has_ticket(&through));

        let node = crate::tailnet::stand_in::put_in_place(name, "100.100.1.2".parse().unwrap(), 22);
        kept().tickets.push(ticket(&through, Duration::ZERO));
        let redial = redial(&target(&params).unwrap()).expect("through the node");
        assert_eq!(redial.target().path(), &Path::Tailnet { host: name.into() });
        assert_eq!(redial.target().id, "tailnet:someone@box.example.ts.net:22");
        assert_eq!(redial.addresses, ["100.100.1.2:60001".parse::<SocketAddr>().unwrap()]);
        // The person no longer lets QUIC go through the node.
        let off = SshParams { quic_tailnet: false, ..params.clone() };
        assert!(super::redial(&target(&off).unwrap()).is_none());
        assert!(!has_ticket(&through));
        // Waiting after failing that way: kept, not dialed.
        through.failed("timed out");
        kept().tickets.push(ticket(&through, Duration::ZERO));
        assert!(super::redial(&target(&params).unwrap()).is_none());
        assert!(has_ticket(&through));
        drop(node);
    }

    #[test]
    fn a_way_given_up_on_waits_from_then_and_its_end_counts_it_once() {
        let _one = one_at_a_time();
        let target = target(&params()).unwrap();
        kept().tickets.push(ticket(&target, Duration::from_millis(500)));
        unanswered(&params(), target.path());
        assert!(!target.may_try(), "nothing dialled from now goes over QUIC");
        assert!(redial(&target).is_none() && !has_ticket(&target));
        assert_eq!(failures(&target), 1);
        // The connection's own end, on its thread, later.
        target.failed("the host's mux server did not answer over it in time");
        assert_eq!(failures(&target), 1, "counted once");
    }

    #[test]
    fn a_connection_the_phone_slept_beside_lasted_the_whole_while() {
        let hour = Duration::from_secs(60 * 60);
        assert!(!Began::now().lasted(SHORT_SESSION));
        // Seconds of the phone awake, an hour on the wall: it slept.
        let slept = Began {
            at: Instant::now(),
            wall: SystemTime::now() - hour,
        };
        assert!(slept.lasted(SHORT_SESSION));
        // The wall clock set back an hour: the monotonic clock still counts.
        let Some(awake) = Instant::now().checked_sub(SHORT_SESSION) else {
            return;
        };
        let set_back = Began {
            at: awake,
            wall: SystemTime::now() + hour,
        };
        assert!(set_back.lasted(SHORT_SESSION));
    }
}
