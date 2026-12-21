//! The protocol moved to QUIC, as the desktop moves it
//! (`wezterm-client/src/quic_way.rs`; `docs/thinkterm/quic.md`).
//!
//! Signed in over SSH, the phone runs `thinkterm cli quic-creds` on the
//! host with a key of its own, made here and kept in memory, and is told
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
//! Only a host reached straight over the phone's own network is tried: one
//! behind a jump host, reached through the app's own tailnet node, or run
//! with a remote command of its own stays on SSH.

use crate::ssh::SshParams;
use anyhow::{anyhow, Result};
use codec::Pdu;
use std::net::SocketAddr;
use std::sync::{Mutex, MutexGuard, PoisonError};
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

/// Where QUIC may be tried for a host: who signs in where, which tells
/// hosts apart, and the names it goes by.
#[derive(Clone)]
pub(crate) struct Target {
    pub(crate) log: ConnectionLog,
    /// `user@host:port`.
    id: String,
    /// The host's own name, then those of its other addresses.
    hosts: Vec<String>,
}

/// Where QUIC may be tried for a connection made with `params`: none when
/// it is turned off, or the connection goes through a jump host or runs a
/// command of its own in place of the proxy. One reached through the app's
/// tailnet is left out later, once that is known (`ssh::signed_in`).
pub(crate) fn target(params: &SshParams) -> Option<Target> {
    let id = quic_id(params)?;
    let mut hosts = vec![params.host.trim().to_string()];
    let others = params.other_addresses.iter().flat_map(|entry| entry.split([',', ' ', '\t', '\n']));
    for (name, _) in others.filter_map(|address| crate::addresses::parse_address(address, params.port)) {
        if !hosts.contains(&name) {
            hosts.push(name);
        }
    }
    Some(Target {
        log: ConnectionLog::begin(),
        id,
        hosts,
    })
}

/// The host `params` dial as what QUIC keeps knows it, `user@host:port`;
/// none where QUIC is not tried for it (`target`).
fn quic_id(params: &SshParams) -> Option<String> {
    let host = params.host.trim();
    if !params.quic || params.jump.is_some() || !params.remote_command.trim().is_empty() || host.is_empty() {
        return None;
    }
    Some(format!("{}@{}:{}", params.user, host, params.port))
}

/// The core gave up on a connection over QUIC to the host `params` dial
/// for want of an answer (`Ended::Unanswered`): QUIC waits for that host
/// from now, and what its server said goes. The connection's own end,
/// which counts it again -- once, as it changes nothing more -- and says
/// so in the log, comes on its thread: maybe after the dial made next has
/// picked its way, which must not be the way that did not answer.
pub(crate) fn unanswered(params: &SshParams) {
    let Some(id) = quic_id(params) else {
        return;
    };
    let mut kept = kept();
    kept.tickets.retain(|ticket| ticket.id != id);
    note_failure(&mut kept.retry, &id, Instant::now());
}

/// When QUIC may be tried again for a host it failed for, and how long
/// that was after the failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Retry {
    after: Instant,
    backoff: Duration,
    failures: u32,
}

/// What a host's server said last time, for a reconnect without SSH.
#[derive(Clone)]
struct Ticket {
    /// The host it was said for (`Target::id`).
    id: String,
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
    cli: String,
    /// The round trip to the server, as the last connection had it.
    rtt: Duration,
}

impl Ticket {
    /// How long a reconnect with it goes alone (`REDIAL_HEAD_START_MARGIN`).
    fn head_start(&self) -> Duration {
        self.rtt
            .saturating_mul(3)
            .saturating_add(REDIAL_HEAD_START_MARGIN)
            .clamp(HEAD_START, REDIAL_TIMEOUT)
    }
}

/// What QUIC keeps for every connection of the app's: the key it connects
/// with, made the first time; what each host's server said last; and the
/// hosts it failed for lately.
struct Kept {
    identity: Option<Identity>,
    tickets: Vec<Ticket>,
    retry: Vec<(String, Retry)>,
}

static KEPT: Mutex<Kept> = Mutex::new(Kept {
    identity: None,
    tickets: Vec::new(),
    retry: Vec::new(),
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
    /// Whether QUIC may be tried for this host now: not while it waits
    /// after failing.
    pub(crate) fn may_try(&self) -> bool {
        may_try_at(&kept().retry, &self.id, Instant::now())
    }

    /// QUIC failed for this host: it waits a while, and what its server
    /// said is no good any more.
    pub(crate) fn failed(&self, why: &'static str) {
        #[cfg(any(target_os = "ios", test))]
        crate::performance::network::note(|s| s.quic_failed(why));
        let mut kept = kept();
        kept.tickets.retain(|ticket| ticket.id != self.id);
        let (wait, failures) = note_failure(&mut kept.retry, &self.id, Instant::now());
        drop(kept);
        self.log.failed(why, failures, wait);
    }

    /// A connection that worked: the failures before it are forgotten,
    /// unless one came after it started, another connection's.
    fn succeeded(&self, kept: &mut Kept, started: Instant) {
        kept.retry.retain(|(host, retry)| *host != self.id || retry.after > started);
    }

    /// The host's server is asked again over SSH: what it said before goes,
    /// whatever it answers -- if it answers no mux server, there is none
    /// left to reconnect to.
    pub(crate) fn asked_again(&self) {
        kept().tickets.retain(|ticket| ticket.id != self.id);
    }
}

/// The app's own tailnet changed: a host reached straight over the phone's
/// network before may now be reached through it, and stays on SSH then
/// (`ssh::run`), so nothing a reconnect would dial at once is kept.
pub(crate) fn tailnet_changed() {
    kept().tickets.clear();
}

/// The key the app connects with, made the first time it is asked for.
pub(crate) fn identity() -> Result<Identity> {
    let mut kept = kept();
    if let Some(identity) = &kept.identity {
        return Ok(identity.clone());
    }
    let identity = Identity::generate()?;
    kept.identity = Some(identity.clone());
    Ok(identity)
}

/// The command that asks the host's mux server, through its CLI at `cli`,
/// to let `identity` in over QUIC, starting the server if need be.
pub(crate) fn creds_command(cli: &str, identity: &Identity) -> String {
    // Hex, so nothing in it means anything to a shell.
    let key: String = identity.public_key().iter().map(|byte| format!("{byte:02x}")).collect();
    format!(
        "exec {} cli --prefer-mux quic-creds --client-key {key}",
        crate::ssh::shell_quote(cli)
    )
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

/// Only the protocol response and exit status tell us how to proceed.
pub(crate) fn read_creds(out: &[u8], status: Option<u32>) -> Result<Asked> {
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
    let timeout = deadline.saturating_duration_since(Instant::now());
    anyhow::ensure!(!timeout.is_zero(), std::io::Error::from(std::io::ErrorKind::TimedOut));
    let dialed = thinkterm_quic::dial(identity, server_key, addresses, timeout).await?;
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
    pub(crate) cli: String,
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
    cli: String,
    /// How long it goes alone once signed in over SSH beside it
    /// (`Ticket::head_start`).
    pub(crate) head_start: Duration,
}

/// What the server for `target` said last time, if it may be dialed with
/// now: kept, not past the time the server keeps the key, and QUIC not
/// waiting after failing for the host.
pub(crate) fn redial(target: &Target) -> Option<Redial> {
    let mut kept = kept();
    if !may_try_at(&kept.retry, &target.id, Instant::now()) {
        return None;
    }
    let identity = kept.identity.clone()?;
    let at = kept.tickets.iter().position(|ticket| ticket.id == target.id)?;
    if kept.tickets[at].good_until.is_some_and(|until| SystemTime::now() >= until) {
        kept.tickets.remove(at);
        return None;
    }
    let ticket = &kept.tickets[at];
    Some(Redial {
        identity,
        server_key: ticket.server_key.clone(),
        addresses: ticket.addresses.clone(),
        cli: ticket.cli.clone(),
        head_start: ticket.head_start(),
    })
}

impl Redial {
    /// Dials the server it is for, within `REDIAL_TIMEOUT`. A server that
    /// turned it away, or answered with another key, is asked again over
    /// SSH next time; one that did not answer is kept: the network may
    /// not be up yet.
    pub(crate) async fn dial(self, target: &Target) -> Result<Carried> {
        let deadline = Instant::now() + REDIAL_TIMEOUT;
        match open(&self.identity, &self.server_key, &self.addresses, deadline).await {
            Ok((stream, dialed)) => {
                target.log.connected("reconnected without SSH", dialed.rtt());
                connected(target, &dialed);
                Ok(Carried {
                    stream,
                    dialed,
                    target: target.clone(),
                    cli: self.cli,
                    began: Began::now(),
                })
            }
            Err(err) => {
                let reason = failure_kind(&err);
                #[cfg(any(target_os = "ios", test))]
                crate::performance::network::note(|s| s.quic_failed(reason));
                log::info!("{}: reconnect failed: {reason}; trying SSH", target.log);
                if thinkterm_quic::refused(&err) {
                    kept().tickets.retain(|ticket| ticket.id != target.id);
                }
                Err(err)
            }
        }
    }
}

/// A connection with what was kept for `target` is open, `dialed`: its time
/// counts from when it ends.
fn connected(target: &Target, dialed: &Dialed) {
    if let Some(ticket) = kept().tickets.iter_mut().find(|ticket| ticket.id == target.id) {
        ticket.good_until = None;
        ticket.rtt = dialed.rtt();
    }
}

/// Connects to the server `asked` names for `target`, as signed in over
/// SSH with `identity` and found at `cli`, within `DIAL_TIMEOUT`: at the
/// host's own addresses, looked up here, where the server said first if it
/// is one of them (`thinkterm_quic::candidates`). Owns what it is given,
/// so that it may be left to end by itself once SSH got there first.
pub(crate) async fn dial(identity: Identity, asked: Asked, target: Target, cli: String) -> Result<Carried> {
    let deadline = Instant::now() + DIAL_TIMEOUT;
    let port = asked.server.port();
    let lookups = target.hosts.clone().into_iter().map(|host| async move {
        tokio::net::lookup_host((host.as_str(), port)).await.map(|found| found.collect::<Vec<_>>())
    });
    let resolve_by = tokio::time::Instant::from_std(deadline.min(Instant::now() + RESOLVE_TIMEOUT));
    let ((stream, dialed), addresses) = thinkterm_quic::dial_as_resolved(
        lookups,
        tokio::time::sleep_until(resolve_by),
        asked.server,
        |_| true,
        |addresses| {
            let (identity, server_key) = (&identity, &asked.server_key);
            async move { open(identity, server_key, &addresses, deadline).await }
        },
    )
    .await?;
    target.log.connected("connected", dialed.rtt());
    // The one that answered first, then the rest.
    let mut kept_addresses = vec![dialed.remote_address()];
    kept_addresses.extend(addresses.into_iter().filter(|a| *a != dialed.remote_address()));
    let ticket = Ticket {
        id: target.id.clone(),
        server_key: asked.server_key,
        addresses: kept_addresses,
        idle_lifetime: asked.idle_lifetime,
        good_until: None,
        cli: cli.clone(),
        rtt: dialed.rtt(),
    };
    let mut kept = kept();
    kept.tickets.retain(|kept| kept.id != ticket.id);
    if kept.tickets.len() >= HOSTS_KEPT {
        kept.tickets.remove(0);
    }
    kept.tickets.push(ticket);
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
    if let Some(ticket) = kept().tickets.iter_mut().find(|ticket| ticket.id == carried.target.id) {
        ticket.good_until = Some(SystemTime::now() + ticket.idle_lifetime.saturating_sub(TICKET_MARGIN));
        ticket.rtt = carried.dialed.rtt();
    }
}

/// How a connection over QUIC came to its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ended {
    /// Let go of: the core closed it.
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
    let closed_with = dialed.close_reason().as_ref().and_then(thinkterm_quic::closed_by_peer_with);
    let (heard, rtt) = (dialed.last_heard(), dialed.rtt());
    dialed.close();
    let lasted = started.lasted(SHORT_SESSION);
    let failed = match how {
        Ended::LetGo => !answered && lasted,
        Ended::Unanswered => true,
        Ended::Probed => !answered,
        Ended::Lost => !answered || !lasted,
    };
    let mut kept = kept();
    if answered && lasted && !failed {
        target.succeeded(&mut kept, started.at);
    }
    let why = match closed_with {
        Some(thinkterm_quic::CLOSE_TURNED_OFF) => Some("the host stopped taking QUIC"),
        Some(thinkterm_quic::CLOSE_GOING_AWAY | thinkterm_quic::CLOSE_REFUSED) => {
            kept.tickets.retain(|ticket| ticket.id != target.id);
            None
        }
        _ if failed => Some(match (how, answered) {
            (Ended::Unanswered, _) => "the host's mux server did not answer over it in time",
            (_, true) => "the connection over it ended as soon as it began",
            (_, false) => "the host's mux server never answered over it",
        }),
        _ => {
            if let Some(ticket) = kept.tickets.iter_mut().find(|ticket| ticket.id == target.id) {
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
    let mut kept = kept();
    kept.identity = None;
    kept.tickets.clear();
    kept.retry.clear();
    guard
}

/// Whether a ticket is kept for `target`, for tests.
#[cfg(test)]
pub(crate) fn has_ticket(target: &Target) -> bool {
    kept().tickets.iter().any(|ticket| ticket.id == target.id)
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
            known_host: None,
            remote_command: String::new(),
            keepalive_secs: 30,
            jump: None,
            quic: true,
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
        assert_eq!(format!("{host:?}"), "SshParams { quic: true, .. }");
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
        let asked = read_creds(&creds_pdu(key.clone(), "192.0.2.7", 60001), Some(0)).unwrap();
        assert_eq!(asked.server, "192.0.2.7:60001".parse().unwrap());
        assert_eq!(asked.server_key, key);
        // Counted on no longer than a week, whatever the server says.
        assert_eq!(asked.idle_lifetime, TICKET_MOST);
        assert_eq!(format!("{asked:?}"), "Asked { .. }");
        assert!(read_creds(&creds_pdu(vec![1, 2, 3], "192.0.2.7", 60001), None).is_err());
        assert!(read_creds(&creds_pdu(key.clone(), "192.0.2.7", 0), None).is_err());
        assert!(read_creds(&creds_pdu(key, "box.example", 60001), None).is_err());
        // A missing server is told apart without quoting the host.
        let err = read_creds(b"alice@box.example", Some(2)).unwrap_err();
        assert_eq!(format!("{err:#}"), "QUIC credentials unavailable");
        assert!(!no_mux_server(&err));
        let err = read_creds(b"", Some(CLI_SERVER_UNREACHABLE)).unwrap_err();
        assert!(no_mux_server(&err));
    }

    #[test]
    fn the_command_carries_the_key_in_hex_to_the_hosts_cli() {
        let identity = Identity::generate().unwrap();
        let command = creds_command("/home/someone/.local/bin/thinkterm", &identity);
        let hex: String = identity.public_key().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            command,
            format!("exec '/home/someone/.local/bin/thinkterm' cli --prefer-mux quic-creds --client-key {hex}")
        );
    }

    fn ticket(id: &str, rtt: Duration) -> Ticket {
        Ticket {
            id: id.into(),
            server_key: Identity::generate().unwrap().public_key().to_vec(),
            addresses: vec!["192.0.2.7:60001".parse().unwrap()],
            idle_lifetime: Duration::from_secs(60 * 60),
            good_until: None,
            cli: "/opt/tt/bin/thinkterm".into(),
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
            assert_eq!(ticket("someone@box.example:22", rtt).head_start(), head_start, "{rtt:?}");
        }
    }

    #[test]
    fn what_a_reconnect_would_dial_goes_once_asked_again_or_the_tailnet_changes() {
        let _one = one_at_a_time();
        let target = target(&params()).unwrap();
        identity().unwrap();
        kept().tickets.push(ticket(&target.id, Duration::from_millis(500)));
        let redial = redial(&target).expect("kept");
        assert_eq!(redial.head_start, Duration::from_millis(1550));
        target.asked_again();
        assert!(super::redial(&target).is_none());
        kept().tickets.push(ticket(&target.id, Duration::ZERO));
        kept().tickets.push(ticket("someone@other.example:22", Duration::ZERO));
        tailnet_changed();
        assert!(kept().tickets.is_empty());
    }

    #[test]
    fn a_way_given_up_on_waits_from_then_and_its_end_counts_it_once() {
        let _one = one_at_a_time();
        let target = target(&params()).unwrap();
        identity().unwrap();
        kept().tickets.push(ticket(&target.id, Duration::from_millis(500)));
        unanswered(&params());
        assert!(!target.may_try(), "nothing dialled from now goes over QUIC");
        assert!(redial(&target).is_none() && !has_ticket(&target));
        assert_eq!(failures(&target), 1);
        // The connection's own end, on its thread, later.
        target.failed("the host's mux server did not answer over it in time");
        assert_eq!(failures(&target), 1, "counted once");
        // Nothing for a host QUIC is not tried for.
        let off = SshParams { quic: false, ..params() };
        unanswered(&off);
        assert_eq!(kept().retry.len(), 1);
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
