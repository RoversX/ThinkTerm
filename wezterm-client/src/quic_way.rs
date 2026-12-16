//! An SSH host's mux connection, moved to QUIC.
//!
//! Signed in over SSH, the client runs `thinkterm cli quic-creds` there
//! with a key of its own, made here and kept in memory, and is told where
//! the host's mux server listens for QUIC and the key it answers with.
//! Then it connects, accepting that key and no other (`thinkterm_quic`).
//! Whatever goes wrong on the way leaves the connection on SSH, as it
//! always was, and QUIC is not tried for that host again for a while, by
//! any connection in this process.
//!
//! What the server said is kept for the next connect: a reconnect after a
//! drop tries it first, without SSH, and is back in a couple of round
//! trips. A server that turns it away, or said it was going, is asked
//! again over SSH; so is one that does not answer, which may have gone
//! away without a word (killed, or its machine restarted) and answer now
//! with another key, or be there still, behind a network that does not let
//! UDP through. Whatever it says then is dialed, and not getting through
//! is QUIC failing. So is a connection over which the mux session never
//! gets going.
//!
//! Only a host reached straight from this machine's own network is tried:
//! one behind a proxy command or jump hosts, on a WireGuard tunnel, or
//! dialed from a set local address stays on SSH; so does one whose agent
//! is forwarded, which only SSH carries. One signed in to through the
//! built-in tailnet is tried too where [`over_tailnet`] says so: its
//! datagrams go through the tailnet's node as well, to the address the
//! node has for the host and nowhere else, and what fails there leaves it
//! on its SSH through the tailnet. It is told apart from the same host
//! reached otherwise: what its server said, and how long QUIC waits after
//! failing, are its own.

use crate::client::read_bytes_until_closed_by;
use anyhow::Context;
use codec::{GetQuicCredsResponse, Pdu};
use config::{SshDomain, SshQuic};
use futures::future::{select, Either};
use smol::channel::Receiver;
use std::future::Future;
use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant, SystemTime};
use thinkterm_quic::{Dialed, Identity, QuicStream};
use wezterm_ssh::{AuthenticationMethod, ConfigMap, Network, SessionEvent};

/// How long a connection may take, after signing in over SSH and from
/// what the server said last time.
const DIAL_TIMEOUT: Duration = Duration::from_secs(4);
const REDIAL_TIMEOUT: Duration = Duration::from_secs(3);

/// How long QUIC goes alone before SSH's own way to the server is started
/// beside it, the first there carrying the connection: longer than the
/// second after which QUIC sends a lost first packet again (three times
/// the 333 ms it takes a round trip to be before it has measured one), so
/// that one lost packet does not leave a connection on SSH for as long as
/// it lasts. Where UDP does not get through, SSH carries it that much
/// later, not a whole [`DIAL_TIMEOUT`] later.
const HEAD_START: Duration = Duration::from_millis(1200);

/// The head start of a reconnect without SSH (see [`HEAD_START`]): half as
/// long again as the two round trips it takes, by the last connection's
/// reckoning, and this much more, but no less than [`HEAD_START`] and no
/// more than [`REDIAL_TIMEOUT`].
const REDIAL_HEAD_START_MARGIN: Duration = Duration::from_millis(50);

/// How long `cli quic-creds` may take, starting the server included, and
/// the most it may print.
const CREDS_TIMEOUT: Duration = Duration::from_secs(20);
const CREDS_MAX: usize = 4 * 1024;

/// How long the host's addresses may take to look up.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(3);

/// After QUIC fails, how long before it is tried again: doubling each
/// time, up to the most.
const BACKOFF_FIRST: Duration = Duration::from_secs(10 * 60);
const BACKOFF_MOST: Duration = Duration::from_secs(8 * 60 * 60);

/// The most hosts [`RETRY`] keeps.
const RETRY_HOSTS: usize = 64;

/// How much sooner than the server forgets the client's key the client
/// stops counting on it; and the longest it counts on it whatever the
/// server says.
const TICKET_MARGIN: Duration = Duration::from_secs(10 * 60);
const TICKET_MOST: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// How often, in seconds, the SSH session of a host QUIC may carry shows
/// it is still there, unless its SSH config says otherwise. One kept open
/// beside QUIC carries nothing else: idle, a NAT would drop it, and one
/// that died with nothing sent on it would go unnoticed.
const KEEP_ALIVE_SECS: &str = "30";

/// Where QUIC would go for a host: who signs in where, which tells hosts
/// apart; its names, as the SSH config has them; which kinds of address it
/// may use; and the network it goes over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    /// `user@hostname:port`, after `tailnet:` through the tailnet.
    id: String,
    hosts: Vec<String>,
    family: Family,
    network: Network,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    Any,
    V4,
    V6,
}

impl Family {
    fn allows(self, ip: &IpAddr) -> bool {
        match self {
            Self::Any => true,
            Self::V4 => ip.is_ipv4(),
            Self::V6 => ip.is_ipv6(),
        }
    }
}

/// The app's own say on QUIC through the built-in tailnet, where it has
/// one: the desktop's switch (see [`set_over_tailnet_preference`]).
type OverTailnet = Arc<dyn Fn() -> Option<bool> + Send + Sync>;

static OVER_TAILNET: RwLock<Option<OverTailnet>> = RwLock::new(None);

/// Installs the app's own say on whether a host signed in to through the
/// built-in tailnet moves to QUIC through it: the desktop's switch, asked
/// at each connection, so it must be cheap. `None` from it, or nothing
/// installed (the TUI, the CLI), leaves it to `quic_over_tailnet` in the
/// configuration.
pub fn set_over_tailnet_preference(preference: impl Fn() -> Option<bool> + Send + Sync + 'static) {
    *OVER_TAILNET.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(preference));
}

/// Whether a host signed in to through the built-in tailnet may move to
/// QUIC through it: as the app's own preference says, else as the
/// configuration does. The host's mux server has a say of its own
/// (`quic_server.over_tailnet`).
pub fn over_tailnet() -> bool {
    // Cloned out, the lock let go of before it is asked.
    let preference = OVER_TAILNET
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    preference
        .and_then(|preference| preference())
        .unwrap_or_else(|| config::configuration().quic_over_tailnet)
}

/// Where QUIC may be tried for `ssh_dom`, reached as `ssh_config` says,
/// with QUIC set to `setting`, and through the built-in tailnet too when
/// `over_tailnet`: none when it may not be.
pub(crate) fn target(
    setting: SshQuic,
    over_tailnet: bool,
    ssh_dom: &SshDomain,
    ssh_config: &ConfigMap,
) -> Option<Target> {
    if setting != SshQuic::Auto
        || ssh_dom.override_proxy_command.is_some()
        || !ssh_dom.jump_hosts.is_empty()
        || kept_on_ssh_by(ssh_config).is_some()
    {
        return None;
    }
    let network = match Network::from_config(ssh_config) {
        Ok(Network::System) => Network::System,
        Ok(Network::Tailnet) if over_tailnet => Network::Tailnet,
        _ => return None,
    };
    let hostname = ssh_config.get("hostname")?.trim();
    if hostname.is_empty() {
        return None;
    }
    let id = format!(
        "{}{}@{}:{}",
        match network {
            Network::Tailnet => "tailnet:",
            _ => "",
        },
        ssh_config.get("user").map_or("", |user| user.trim()),
        hostname,
        ssh_config.get("port").map_or("22", |port| port.trim()),
    );
    let mut hosts = vec![hostname.to_string()];
    // Through the tailnet, the one name the node is asked about: its
    // other addresses are the system's network's.
    if let Some(others) = ssh_config
        .get(wezterm_ssh::OTHER_ADDRESSES)
        .filter(|_| network == Network::System)
    {
        for host in others.split_whitespace().filter_map(host_of) {
            if !hosts.contains(&host) {
                hosts.push(host);
            }
        }
    }
    let family = match ssh_config
        .get("addressfamily")
        .map(|family| family.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("inet") => Family::V4,
        Some("inet6") => Family::V6,
        _ => Family::Any,
    };
    Some(Target {
        id,
        hosts,
        family,
        network,
    })
}

/// What in the SSH config a host is reached with keeps its connection on
/// SSH, by the option's name in ssh_config(5): a way there that QUIC
/// would not take (jump hosts, a proxy command, a set local address), or
/// agent forwarding, which only SSH carries. None when nothing does.
pub fn kept_on_ssh_by(ssh_config: &ConfigMap) -> Option<&'static str> {
    if wezterm_ssh::has_jump_hosts(ssh_config) {
        Some("ProxyJump")
    } else if ssh_config
        .get("proxycommand")
        .is_some_and(|command| !command.trim().eq_ignore_ascii_case("none"))
    {
        Some("ProxyCommand")
    } else if wezterm_ssh::forwards_agent(ssh_config) {
        Some("ForwardAgent")
    } else if ssh_config.contains_key("bindaddress") {
        Some("BindAddress")
    } else if ssh_config.contains_key("bindinterface") {
        Some("BindInterface")
    } else {
        None
    }
}

/// Has a session signed in with `ssh_config` show it is still there every
/// [`KEEP_ALIVE_SECS`], unless the config already says how often
/// (`ServerAliveInterval`, 0 for never).
pub(crate) fn keep_alive(ssh_config: &mut ConfigMap) {
    ssh_config
        .entry("serveraliveinterval".to_string())
        .or_insert_with(|| KEEP_ALIVE_SECS.to_string());
}

/// The host in one of a host's other addresses: `host`, `host:port`,
/// `[v6]:port`, or an IPv6 address with no port.
fn host_of(address: &str) -> Option<String> {
    let address = address.trim();
    let host = if let Some(rest) = address.strip_prefix('[') {
        rest.split_once(']')?.0
    } else {
        match address.split_once(':') {
            Some((host, port)) if !port.contains(':') => host,
            _ => address,
        }
    };
    (!host.is_empty()).then(|| host.to_string())
}

/// When QUIC may be tried again for a host it failed for, and how long
/// that was after the failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Retry {
    after: Instant,
    backoff: Duration,
}

/// The hosts QUIC failed for lately, by [`Target::id`]: one list for every
/// connection in this process, so that a second window on a host whose UDP
/// does not get through waits as the first does.
static RETRY: Mutex<Vec<(String, Retry)>> = Mutex::new(Vec::new());

/// What the lock guards is whole after any one statement.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether QUIC may be tried for host `id` at `now`.
fn may_try_at(hosts: &[(String, Retry)], id: &str, now: Instant) -> bool {
    hosts
        .iter()
        .find(|(host, _)| host == id)
        .map_or(true, |(_, retry)| now >= retry.after)
}

/// Notes that QUIC failed for host `id` at `now`, and says how long until
/// it is tried again: the first wait, or twice the last once that is
/// over. A failure while it waits -- another connection's, that started
/// before -- changes nothing. Past [`RETRY_HOSTS`] hosts, the one to be
/// tried soonest is forgotten.
fn note_failure(hosts: &mut Vec<(String, Retry)>, id: &str, now: Instant) -> Duration {
    if let Some((_, retry)) = hosts.iter_mut().find(|(host, _)| host == id) {
        if now < retry.after {
            return retry.after.saturating_duration_since(now);
        }
        retry.backoff = retry.backoff.saturating_mul(2).min(BACKOFF_MOST);
        retry.after = now + retry.backoff;
        return retry.backoff;
    }
    if hosts.len() >= RETRY_HOSTS {
        if let Some(soonest) = hosts
            .iter()
            .enumerate()
            .min_by_key(|(_, (_, retry))| retry.after)
            .map(|(at, _)| at)
        {
            hosts.swap_remove(soonest);
        }
    }
    hosts.push((
        id.to_string(),
        Retry {
            after: now + BACKOFF_FIRST,
            backoff: BACKOFF_FIRST,
        },
    ));
    BACKOFF_FIRST
}

impl Target {
    /// Whether QUIC may be tried for this host now: not while it waits
    /// after failing.
    pub(crate) fn may_try(&self) -> bool {
        may_try_at(&lock(&RETRY), &self.id, Instant::now())
    }

    pub(crate) fn failed(&self, why: &anyhow::Error) {
        let wait = note_failure(&mut lock(&RETRY), &self.id, Instant::now());
        log::info!(
            "QUIC to {}: {why:#}; staying on SSH, and trying QUIC again in {wait:?}",
            self.id
        );
    }

    fn succeeded(&self, started: Instant) {
        // A long-running session must not erase a newer failure recorded
        // by another connection to this host.
        lock(&RETRY).retain(|(host, retry)| *host != self.id || retry.after > started);
    }

    /// The way to this host's server at `addresses`: through the tailnet,
    /// to the first of them alone.
    fn route<'a>(&'a self, addresses: &'a [SocketAddr]) -> anyhow::Result<Route<'a>> {
        match self.network {
            Network::Tailnet => match (self.hosts.first(), addresses.first()) {
                (Some(host), Some(at)) => Ok(Route::Tailnet { host, at: *at }),
                _ => anyhow::bail!("no address of the host to try QUIC at"),
            },
            _ => Ok(Route::System(addresses)),
        }
    }
}

/// Where a connection to a host's server goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route<'a> {
    /// From this machine's own network, to the first of these addresses to
    /// answer.
    System(&'a [SocketAddr]),
    /// Through the built-in tailnet's node, to `at` and nowhere else: the
    /// node sends there only once `host`, as the SSH config names it, is
    /// the machine of the tailnet at that address.
    Tailnet { host: &'a str, at: SocketAddr },
}

/// What the server said last time, kept for reconnecting without SSH.
#[derive(Debug)]
struct Ticket {
    /// The host it was said for.
    target: Target,
    server_key: Vec<u8>,
    addresses: Vec<SocketAddr>,
    idle_lifetime: Duration,
    /// Until when the server keeps the client's key, counted from about
    /// when the last connection ended; none while one is open. Wall-clock
    /// time: a machine asleep does not count its sleep in `Instant`, and
    /// the server does.
    good_until: Option<SystemTime>,
    /// The round trip to the server, as the last connection had it.
    rtt: Duration,
}

impl Ticket {
    /// How long a reconnect with it goes alone (see
    /// [`REDIAL_HEAD_START_MARGIN`]).
    fn head_start(&self) -> Duration {
        self.rtt
            .saturating_mul(3)
            .saturating_add(REDIAL_HEAD_START_MARGIN)
            .clamp(HEAD_START, REDIAL_TIMEOUT)
    }
}

/// One host's QUIC, as its connection's reconnects see it.
#[derive(Debug, Default)]
pub(crate) struct QuicClient {
    /// The key this client connects with, made the first time it is.
    identity: Option<Identity>,
    ticket: Option<Ticket>,
    /// Whether a reconnect may use the ticket: not where every connect is
    /// to sign in over SSH, to keep that session (see `ssh_connect`).
    redial: bool,
    /// Whether the last sign-in over SSH asked nothing of anyone and
    /// could not have: a reconnect without SSH that takes long signs in
    /// again beside it only then (see [`QuicClient::redial`]).
    unattended: bool,
    /// The connection the last connect made, while it lasts, and the host
    /// it went to.
    dialed: Option<(Dialed, Target)>,
}

pub(crate) enum Redial<S> {
    Connected(QuicStream, Dialed),
    /// Signed in over SSH beside the reconnect without it, before that
    /// connected.
    SignedIn(S),
    AskOverSsh,
}

/// What came of asking for QUIC over SSH, with SSH's own way to the server
/// started beside it if QUIC took long.
pub(crate) enum OverSsh<P> {
    Quic(QuicStream, Dialed),
    /// SSH's own way, there first.
    Ssh(P),
    /// QUIC did not work, and SSH's own way was not started or did not
    /// work either: SSH is to carry the connection as ever.
    Neither,
}

/// Opening a stream says nothing about whether the mux can use it.
pub(crate) enum MuxSession {
    Failed,
    Abandoned,
    Healthy { started: Instant },
}

impl QuicClient {
    /// A password-authenticated host needs its live SSH session for reverse
    /// access, even if this particular reconnect falls back to the SSH proxy.
    pub(crate) fn signed_in(&mut self, sess: &wezterm_ssh::Session) -> bool {
        let password_only = sess
            .authentication_info()
            .is_some_and(|info| info.is_verified_password_only());
        self.redial = !password_only;
        password_only
    }

    /// Notes how the latest sign-in over SSH went, on `sess` with
    /// `ssh_config`: one that `asked` anything -- a host key to trust, an
    /// answer to a prompt -- or signed in otherwise than with keys, or could
    /// have used a security key, which waits for a touch, may need someone
    /// to answer next time too.
    pub(crate) fn signed_in_as(
        &mut self,
        sess: &wezterm_ssh::Session,
        asked: bool,
        ssh_config: &ConfigMap,
    ) {
        let methods = sess
            .authentication_info()
            .filter(|info| info.is_complete() && info.host_is_verified())
            .map(|info| info.methods());
        self.unattended = needs_nobody(asked, methods, || {
            !wezterm_ssh::security_key_files(ssh_config).is_empty()
        });
    }

    /// Retire the connection according to the mux session it carried.
    ///
    /// How it ended says what is left of what the server said: a server
    /// that went away or forgot the key took it with it, and one that
    /// turned QUIC off is left alone for a while. A mux session that never
    /// got going over it -- the handshake through, and then nothing worked
    /// -- is QUIC failing: SSH carries this host's connections for a while.
    /// Otherwise the server keeps the key for its idle lifetime, from when
    /// the connection ended for it: no sooner than this client last heard
    /// from it.
    pub(crate) fn connection_ended(&mut self, session: MuxSession) {
        let Some((dialed, target)) = self.dialed.take() else {
            return;
        };
        let closed_with = dialed
            .close_reason()
            .as_ref()
            .and_then(thinkterm_quic::closed_by_peer_with);
        let rtt = dialed.rtt();
        dialed.close();
        if let MuxSession::Healthy { started } = session {
            target.succeeded(started);
        }
        match closed_with {
            Some(thinkterm_quic::CLOSE_TURNED_OFF) => {
                self.ticket = None;
                target.failed(&anyhow::anyhow!("the host stopped taking QUIC"));
            }
            Some(thinkterm_quic::CLOSE_GOING_AWAY | thinkterm_quic::CLOSE_REFUSED) => {
                self.ticket = None;
            }
            _ if matches!(session, MuxSession::Failed) => {
                self.ticket = None;
                target.failed(&anyhow::anyhow!(
                    "the mux session over it ended before it got going"
                ));
            }
            _ => {
                if let Some(ticket) = &mut self.ticket {
                    let heard = dialed.last_heard().unwrap_or_else(SystemTime::now);
                    ticket.good_until =
                        Some(heard + ticket.idle_lifetime.saturating_sub(TICKET_MARGIN));
                    ticket.rtt = rtt;
                }
            }
        }
    }

    fn connected(&mut self, target: &Target, dialed: &Dialed) {
        self.dialed = Some((dialed.clone(), target.clone()));
        if let Some(ticket) = &mut self.ticket {
            ticket.good_until = None;
            ticket.rtt = dialed.rtt();
        }
    }

    /// Connects to `target` with what its server said last time, without
    /// SSH.
    ///
    /// Where the last sign-in over SSH needed nobody to answer it, one that
    /// takes long has `sign_in` sign in over SSH beside it once its head
    /// start is over ([`Ticket::head_start`]), and the first there wins: the
    /// sign-in is dropped, or the reconnect left to end by itself, closed if
    /// it connects. Otherwise it goes on alone until [`REDIAL_TIMEOUT`]: a
    /// sign-in that may need someone to answer is not made for nothing.
    pub(crate) fn redial<S, F>(&mut self, target: &Target, sign_in: impl FnOnce() -> F) -> Redial<S>
    where
        F: Future<Output = anyhow::Result<S>>,
    {
        if !self.redial || !target.may_try() {
            return Redial::AskOverSsh;
        }
        let (Some(identity), Some(ticket)) = (&self.identity, &self.ticket) else {
            return Redial::AskOverSsh;
        };
        // Said for another host, or past the time the server keeps the
        // key: no good.
        if ticket.target != *target
            || ticket
                .good_until
                .is_some_and(|until| SystemTime::now() >= until)
        {
            self.ticket = None;
            return Redial::AskOverSsh;
        }
        let head_start = ticket.head_start();
        let dialing = {
            let identity = identity.clone();
            let server_key = ticket.server_key.clone();
            let addresses = ticket.addresses.clone();
            let target = target.clone();
            Dialing::start(
                "quic-redial",
                REDIAL_TIMEOUT,
                move |deadline| {
                    let route = target.route(&addresses)?;
                    smol::block_on(open(&identity, &server_key, route, deadline))
                },
                |late| match late {
                    Ok((_, dialed)) => {
                        log::info!(
                            "QUIC: back at {} without SSH only once signed in over SSH; \
                             closing it",
                            dialed.remote_address()
                        );
                        dialed.close();
                    }
                    Err(err) => {
                        log::info!("QUIC: no answer reconnecting without SSH: {err:#}")
                    }
                },
            )
        };
        let sign_in = self.unattended.then_some(sign_in);
        match smol::block_on(race(&dialing, head_start, sign_in)) {
            Raced::Quic((stream, dialed)) => {
                log::info!("QUIC: back at {} without SSH", dialed.remote_address());
                self.connected(target, &dialed);
                Redial::Connected(stream, dialed)
            }
            Raced::Other(signed_in, failed) => {
                match failed {
                    Some(err) => self.redial_failed(&err),
                    None => log::info!(
                        "QUIC: signed in over SSH beside a reconnect without it, which had not \
                         connected {head_start:?} after setting out"
                    ),
                }
                Redial::SignedIn(signed_in)
            }
            Raced::Neither(err, _) => {
                self.redial_failed(&err);
                Redial::AskOverSsh
            }
        }
    }

    fn redial_failed(&mut self, err: &anyhow::Error) {
        if thinkterm_quic::refused(err) {
            // Restarted, or forgot the key: SSH asks again.
            log::info!("QUIC: turned away reconnecting without SSH: {err:#}");
            self.ticket = None;
        } else {
            // Nothing answered: the network may not be up yet, the server
            // may have gone away without a word, or UDP may not get
            // through. Signed in over SSH, the server is asked again, and
            // whatever it says is dialed (`over_ssh`). Kept meanwhile, for
            // a sign-in that does not get through either.
            log::info!("QUIC: no answer reconnecting without SSH: {err:#}");
        }
    }

    /// Asks `target`'s server for a way in over `sess`, running the
    /// command `command` makes of the client's public key (in hex), and
    /// takes it. Should QUIC not connect within [`HEAD_START`], SSH's own
    /// way to the server, `ssh_way`, is started beside it, and the first
    /// there wins: SSH's way is dropped, or QUIC left to end by itself,
    /// closed if it connects.
    ///
    /// QUIC failing has it wait a while for this host -- unless what
    /// failed was finding its mux server at all, which says nothing about
    /// QUIC. A timeout opening the channel or reading the response retires
    /// the SSH session.
    ///
    /// What the server says is dialed even when it is what a redial just
    /// went unanswered at: the network may have come up since, or the
    /// server listen there again. Not getting through then is UDP not
    /// getting through, and waiting a while spares every reconnect a dial
    /// that would only wait out its time.
    pub(crate) fn over_ssh<P, F>(
        &mut self,
        sess: &wezterm_ssh::Session,
        command: impl FnOnce(&str) -> String,
        target: &Target,
        ssh_way: impl FnOnce() -> F,
    ) -> Result<OverSsh<P>, ExecTimedOut>
    where
        F: Future<Output = anyhow::Result<P>>,
    {
        // Whatever the server said before, it is asked again.
        self.ticket = None;
        let asked = match self.ask(sess, command) {
            Ok(asked) => asked,
            Err(err) => {
                if err.chain().any(|cause| cause.is::<NoMuxServer>()) {
                    // A reconnect after the server stopped: SSH finds the
                    // same, starts one in the end, and QUIC is asked of it.
                    log::info!("QUIC: {err:#}; staying on SSH");
                } else {
                    target.failed(&err);
                }
                if err.is::<ExecTimedOut>() {
                    return Err(ExecTimedOut);
                }
                return Ok(OverSsh::Neither);
            }
        };
        let dialing = {
            let identity = asked.identity;
            let server_key = asked.server_key.clone();
            let server = asked.server;
            let target = target.clone();
            let left = target.clone();
            Dialing::start(
                "quic-dial",
                DIAL_TIMEOUT,
                move |deadline| {
                    smol::block_on(first_dial(
                        &identity,
                        &server_key,
                        &target,
                        server,
                        deadline,
                    ))
                },
                move |late| match late {
                    Ok(((_, dialed), _)) => {
                        log::info!(
                            "QUIC: connected at {} only once SSH had; closing it",
                            dialed.remote_address()
                        );
                        dialed.close();
                    }
                    Err(err) => left.failed(&err),
                },
            )
        };
        match smol::block_on(race(&dialing, HEAD_START, Some(ssh_way))) {
            Raced::Quic(((stream, dialed), addresses)) => {
                log::info!("QUIC: connected at {}", dialed.remote_address());
                // The one that answered first, then the rest.
                let mut kept = vec![dialed.remote_address()];
                kept.extend(
                    addresses
                        .into_iter()
                        .filter(|a| *a != dialed.remote_address()),
                );
                self.ticket = Some(Ticket {
                    target: target.clone(),
                    server_key: asked.server_key,
                    addresses: kept,
                    idle_lifetime: asked.idle_lifetime,
                    good_until: None,
                    rtt: dialed.rtt(),
                });
                self.connected(target, &dialed);
                Ok(OverSsh::Quic(stream, dialed))
            }
            Raced::Other(way, failed) => {
                match failed {
                    Some(err) => target.failed(&err),
                    None => log::info!(
                        "QUIC: not connected {HEAD_START:?} after setting out, and the SSH \
                         proxy started first; staying on SSH"
                    ),
                }
                Ok(OverSsh::Ssh(way))
            }
            Raced::Neither(err, proxy_error) => {
                target.failed(&err);
                if proxy_error.is_some_and(|why| why.is::<ExecTimedOut>()) {
                    return Err(ExecTimedOut);
                }
                Ok(OverSsh::Neither)
            }
        }
    }

    fn ask(
        &mut self,
        sess: &wezterm_ssh::Session,
        command: impl FnOnce(&str) -> String,
    ) -> anyhow::Result<Asked> {
        let identity = match &self.identity {
            Some(identity) => identity.clone(),
            None => {
                let identity = Identity::generate()?;
                self.identity = Some(identity.clone());
                identity
            }
        };
        let creds = fetch_creds(
            sess,
            &command(&hex::encode(identity.public_key())),
            Instant::now() + CREDS_TIMEOUT,
        )?;
        let server = checked(&creds)?;
        Ok(Asked {
            identity,
            server_key: creds.server_key,
            server,
            idle_lifetime: Duration::from_secs(creds.idle_lifetime_secs).min(TICKET_MOST),
        })
    }
}

/// Whether a sign-in like one that `asked` so, and signed in with
/// `methods` -- none where how is not certain -- needs nobody to answer
/// it: keys alone, with no passphrase asked for, and no security key that
/// could have been used (`security_keys`), which waits for a touch.
fn needs_nobody(
    asked: bool,
    methods: Option<&[AuthenticationMethod]>,
    security_keys: impl FnOnce() -> bool,
) -> bool {
    !asked
        && methods.is_some_and(|methods| {
            !methods.is_empty()
                && methods.iter().all(|method| {
                    matches!(
                        method,
                        AuthenticationMethod::None | AuthenticationMethod::PublicKey
                    )
                })
        })
        && !security_keys()
}

/// What a host's server said over SSH, checked: where to find it, the key
/// it answers with, and how long it keeps the client's.
struct Asked {
    identity: Identity,
    server_key: Vec<u8>,
    server: SocketAddr,
    idle_lifetime: Duration,
}

/// A dial in a thread of its own, which a race may leave behind: whatever
/// it comes to then -- once it ends, or already, unread -- is `late`'s to
/// deal with.
struct Dialing<Q> {
    deadline: Instant,
    timed_out: Arc<AtomicBool>,
    outcome: Receiver<anyhow::Result<Q>>,
    late: Arc<dyn Fn(anyhow::Result<Q>) + Send + Sync>,
}

impl<Q: Send + 'static> Dialing<Q> {
    fn start(
        name: &str,
        timeout: Duration,
        dial: impl FnOnce(Instant) -> anyhow::Result<Q> + Send + 'static,
        late: impl Fn(anyhow::Result<Q>) + Send + Sync + 'static,
    ) -> Self {
        let deadline = Instant::now() + timeout;
        let (tell, outcome) = smol::channel::bounded(1);
        let timed_out = Arc::new(AtomicBool::new(false));
        let reported = Arc::clone(&timed_out);
        let late: Arc<dyn Fn(anyhow::Result<Q>) + Send + Sync> = Arc::new(move |result| {
            // A timeout already went through the ordinary failure path.
            // A late success still needs its connection closed.
            if result.is_ok() || !reported.load(Ordering::Acquire) {
                late(result);
            }
        });
        let left = Arc::clone(&late);
        let started = std::thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                if let Err(unread) = tell.try_send(dial(deadline)) {
                    left(unread.into_inner());
                }
            });
        if let Err(err) = started {
            // The channel closed with it: `ended` says so.
            log::warn!("QUIC: could not start {name}: {err:#}");
        }
        Self {
            deadline,
            timed_out,
            outcome,
            late,
        }
    }

    /// How the dial ended, once it has.
    async fn ended(&self) -> anyhow::Result<Q> {
        // A holder or resolver can block outside the QUIC runtime. Bound
        // the caller's wait too, and let Drop collect a late connection.
        let outcome = self.outcome.recv();
        futures::pin_mut!(outcome);
        match select(outcome, smol::Timer::at(self.deadline)).await {
            Either::Left((Ok(outcome), _)) => outcome,
            Either::Left((Err(_), _)) => Err(anyhow::anyhow!("QUIC: the dial did not run")),
            Either::Right(_) => {
                self.timed_out.store(true, Ordering::Release);
                anyhow::bail!("QUIC: no answer before the dial deadline")
            }
        }
    }
}

impl<Q> Drop for Dialing<Q> {
    fn drop(&mut self) {
        // From here on the dial hands what it comes to to `late` itself.
        self.outcome.close();
        if let Ok(unread) = self.outcome.try_recv() {
            (self.late)(unread);
        }
    }
}

/// What came of a dial raced against another way to the server.
enum Raced<Q, P> {
    /// The dial connected: before the other way got there, or after it
    /// failed.
    Quic(Q),
    /// The other way got there first, or after the dial failed, as said.
    Other(P, Option<anyhow::Error>),
    /// The dial failed, and the other way did too, or was never taken.
    Neither(anyhow::Error, Option<anyhow::Error>),
}

/// The dial `dialing` alone for `head_start`, then beside the other way
/// to the server, `other`, where there is one: the first there wins, and
/// one that fails leaves the other to go on. The loser is dropped; a dial
/// is left to end by itself (see [`Dialing`]).
async fn race<Q, P, F>(
    dialing: &Dialing<Q>,
    head_start: Duration,
    other: Option<impl FnOnce() -> F>,
) -> Raced<Q, P>
where
    Q: Send + 'static,
    F: Future<Output = anyhow::Result<P>>,
{
    let dial = dialing.ended();
    futures::pin_mut!(dial);
    match select(dial.as_mut(), smol::Timer::after(head_start)).await {
        Either::Left((Ok(connected), _)) => return Raced::Quic(connected),
        Either::Left((Err(err), _)) => return Raced::Neither(err, None),
        Either::Right(_) => {}
    }
    let Some(other) = other else {
        return match dial.await {
            Ok(connected) => Raced::Quic(connected),
            Err(err) => Raced::Neither(err, None),
        };
    };
    let other = other();
    futures::pin_mut!(other);
    match select(dial, other).await {
        Either::Left((Ok(connected), _)) => Raced::Quic(connected),
        Either::Left((Err(err), other)) => match other.await {
            Ok(there) => Raced::Other(there, Some(err)),
            Err(why) => {
                log::info!("QUIC failed, and so did the way over SSH beside it: {why:#}");
                Raced::Neither(err, Some(why))
            }
        },
        Either::Right((Ok(there), _)) => Raced::Other(there, None),
        Either::Right((Err(why), dial)) => {
            log::info!("the way over SSH beside QUIC failed: {why:#}");
            match dial.await {
                Ok(connected) => Raced::Quic(connected),
                Err(err) => Raced::Neither(err, Some(why)),
            }
        }
    }
}

/// DNS is part of the race. Tailnet addresses are validated by the node
/// and never passed to the system resolver.
async fn first_dial(
    identity: &Identity,
    server_key: &[u8],
    target: &Target,
    server: SocketAddr,
    deadline: Instant,
) -> anyhow::Result<((QuicStream, Dialed), Vec<SocketAddr>)> {
    if target.network == Network::Tailnet {
        anyhow::ensure!(
            target.family.allows(&server.ip()),
            "wrong tailnet address family"
        );
        let addresses = vec![server];
        let connected = open(identity, server_key, target.route(&addresses)?, deadline).await?;
        return Ok((connected, addresses));
    }
    let lookups = target
        .hosts
        .iter()
        .map(|host| smol::net::resolve((host.as_str(), server.port())));
    dial_as_resolved(
        lookups,
        deadline.min(Instant::now() + RESOLVE_TIMEOUT),
        server,
        target.family,
        |addresses| async move {
            open(identity, server_key, Route::System(&addresses), deadline).await
        },
    ).await
}

/// Connect and open a mux stream within the remaining dial budget.
async fn open(
    identity: &Identity,
    server_key: &[u8],
    route: Route<'_>,
    deadline: Instant,
) -> anyhow::Result<(QuicStream, Dialed)> {
    let timeout = deadline.saturating_duration_since(Instant::now());
    anyhow::ensure!(!timeout.is_zero(), "QUIC: dial deadline expired");
    let dialed = match route {
        Route::System(addresses) => {
            thinkterm_quic::dial(identity, server_key, addresses, timeout).await?
        }
        Route::Tailnet { host, at } => {
            let (carrier, local) =
                wezterm_ssh::dial_datagrams(&Network::Tailnet, host, at, timeout, &|| {
                    Instant::now() >= deadline
                })?;
            anyhow::ensure!(
                Instant::now() < deadline,
                "QUIC: tailnet dial deadline expired"
            );
            let relay = thinkterm_quic::Relay::start(carrier.into(), local, Some(at))
                .context("relaying QUIC through the tailnet")?;
            thinkterm_quic::dial_through(
                identity,
                server_key,
                relay,
                at,
                deadline.saturating_duration_since(Instant::now()),
            )
            .await?
        }
    };
    // A peer can complete TLS but never grant stream credit. Opening the
    // first mux stream shares the dial budget so SSH can still take over.
    let stream = smol::future::or(dialed.open_stream(), async {
        smol::Timer::at(deadline).await;
        dialed.close();
        anyhow::bail!("QUIC: no mux stream within {timeout:.1?}")
    })
    .await?;
    Ok((stream, dialed))
}

/// The status `thinkterm cli` exits with when it cannot reach a mux server
/// (`ServerUnreachable` in `wezterm/src/cli/mod.rs`): with
/// `--no-auto-start`, when none is running.
const CLI_SERVER_UNREACHABLE: u32 = 4;

/// The host's ThinkTerm found no mux server to ask.
#[derive(Debug)]
struct NoMuxServer;

impl std::fmt::Display for NoMuxServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the host's mux server is not running")
    }
}

impl std::error::Error for NoMuxServer {}

#[derive(Debug, thiserror::Error)]
#[error("the SSH channel request timed out")]
pub(crate) struct ExecTimedOut;

/// Watches the SSH session that a password-only host's connection keeps
/// beside QUIC for ThinkTerm Connect (`ConnectTransport`), with `events`
/// as it signed in. Once that session is no good (see
/// [`kept_session_failed`]) while it is still the one kept (`live`), the
/// QUIC connection is ended too: the reconnect that follows signs in
/// again and keeps another, as when SSH carried both.
pub(crate) fn watch_kept_session(
    events: Receiver<SessionEvent>,
    suspect: Receiver<()>,
    live: Weak<AtomicBool>,
    dialed: Dialed,
) {
    smol::spawn(async move {
        let quic = dialed.clone();
        let quic_over = async move { quic.closed().await };
        let Some(why) = kept_session_failed(events, suspect, quic_over).await else {
            return;
        };
        if live
            .upgrade()
            .is_some_and(|live| live.swap(false, Ordering::AcqRel))
        {
            log::warn!("{why}; ending QUIC as well, to sign in again");
            dialed.close();
        }
    })
    .detach();
}

/// Why the SSH session kept beside QUIC is no good any more: it has
/// ended, which its events do with it, or a channel on it did not open in
/// time (`suspect`). None once the QUIC connection is over first, which
/// the session goes with anyway.
async fn kept_session_failed(
    events: Receiver<SessionEvent>,
    suspect: Receiver<()>,
    quic_over: impl std::future::Future<Output = ()>,
) -> Option<&'static str> {
    smol::future::or(
        async {
            quic_over.await;
            None
        },
        smol::future::or(
            async {
                // Whatever it still says, nobody is waiting to hear.
                while events.recv().await.is_ok() {}
                Some("the SSH session kept beside QUIC for ThinkTerm Connect has ended")
            },
            async {
                match suspect.recv().await {
                    Ok(()) => Some(
                        "a channel on the SSH session kept beside QUIC for ThinkTerm \
                         Connect did not open in time",
                    ),
                    // Nobody left to say so: the others settle it.
                    Err(_) => std::future::pending().await,
                }
            },
        ),
    )
    .await
}

/// Runs `command` over `sess` and reads the answer it prints.
///
/// Nothing here waits on the host past [`CREDS_TIMEOUT`]: the answer is
/// what it printed; how it exited and its error output are only looked at
/// for saying why there is none. Our ends of the channel close as this
/// returns, which ends it if the command has not.
fn fetch_creds(
    sess: &wezterm_ssh::Session,
    command: &str,
    deadline: Instant,
) -> anyhow::Result<GetQuicCredsResponse> {
    // An exec acknowledgement alone is no proof that the SSH transport
    // still works. Never queue a proxy request behind a stalled worker.
    let timed_out = || {
        sess.shutdown();
        ExecTimedOut
    };
    let exec = smol::block_on(smol::future::or(sess.exec(command, None), async {
        smol::Timer::at(deadline).await;
        Err(timed_out().into())
    }))?;
    // Kept open until the answer is in: closing our end of its input
    // early closes the whole channel, losing the answer.
    let _stdin = exec.stdin;
    let mut child = exec.child;
    let mut stdout = exec.stdout;
    let mut stderr = exec.stderr;
    let (said_tx, said_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut said = Vec::new();
        let _ = (&mut stderr).take(CREDS_MAX as u64).read_to_end(&mut said);
        let _ = said_tx.send(String::from_utf8_lossy(&said).trim().to_string());
    });
    let output = match read_bytes_until_closed_by(&mut stdout, deadline, CREDS_MAX) {
        Err(err) if err.kind() == std::io::ErrorKind::TimedOut => return Err(timed_out().into()),
        other => other.context("reading QUIC credentials over SSH")?,
    };
    match smol::block_on(Pdu::decode_async_bounded(&mut &output[..], None, CREDS_MAX)) {
        Ok(decoded) => match decoded.pdu {
            Pdu::GetQuicCredsResponse(creds) => Ok(creds),
            other => anyhow::bail!("the host answered for QUIC with {}", other.pdu_name()),
        },
        Err(_) => {
            let said = match said_rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(said) => said,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => return Err(timed_out().into()),
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => String::new(),
            };
            // Its output has ended, so it has too, or is about to: the
            // status comes with the channel's end.
            let status = smol::block_on(smol::future::or(
                async { Ok(child.async_wait().await.ok()) },
                async {
                    smol::Timer::at(deadline).await;
                    Err(timed_out())
                },
            ))?;
            let why = format!(
                "the host's ThinkTerm did not let QUIC in{}",
                if said.is_empty() {
                    String::new()
                } else {
                    format!(": {said}")
                }
            );
            Err(
                if status.is_some_and(|status| status.exit_code() == CLI_SERVER_UNREACHABLE) {
                    anyhow::Error::new(NoMuxServer).context(why)
                } else {
                    anyhow::anyhow!(why)
                },
            )
        }
    }
}

/// The server's address in what it said, once what it said is all as it
/// should be.
fn checked(creds: &GetQuicCredsResponse) -> anyhow::Result<SocketAddr> {
    anyhow::ensure!(
        thinkterm_quic::is_public_key(&creds.server_key),
        "the host's QUIC key is not one ThinkTerm makes"
    );
    anyhow::ensure!(creds.port != 0, "the host gave no QUIC port");
    let ip: IpAddr = creds
        .address
        .parse()
        .map_err(|_| anyhow::anyhow!("the host gave {:?} as its QUIC address", creds.address))?;
    Ok(SocketAddr::new(ip, creds.port))
}

/// Start each batch as soon as its name resolves. Keep trying later
/// answers while earlier dials are in flight. The server's advertised
/// address alone is a last resort, only once *no* name produced an IP.
async fn dial_as_resolved<F, D, T>(
    lookups: impl IntoIterator<Item = F>,
    resolve_by: Instant,
    server: SocketAddr,
    family: Family,
    mut dial: impl FnMut(Vec<SocketAddr>) -> D,
) -> anyhow::Result<(T, Vec<SocketAddr>)>
where
    F: Future<Output = std::io::Result<Vec<SocketAddr>>>,
    D: Future<Output = anyhow::Result<T>>,
{
    use futures::stream::{self, FuturesUnordered, StreamExt};
    use thinkterm_quic::DIAL_MAX_ADDRESSES;

    let pending: FuturesUnordered<_> = lookups
        .into_iter()
        .enumerate()
        .map(|(index, lookup)| async move { (index, lookup.await) })
        .collect();
    let mut answers = vec![Vec::new(); pending.len()];
    let mut tried = Vec::new();
    let connected = {
        let attempts = pending
            .take_until(smol::Timer::at(resolve_by))
            .map(Some)
            .chain(stream::once(std::future::ready(None)))
            .filter_map(|answer| {
                let mut batch = match answer {
                    Some((index, Ok(addrs))) if !addrs.is_empty() => {
                        let ips = &mut answers[index];
                        ips.extend(addrs.into_iter().map(|a| a.ip()));
                        candidates(server, ips, family)
                    }
                    None if answers.iter().all(Vec::is_empty) => candidates(server, &[], family),
                    _ => Vec::new(),
                };
                batch.retain(|address| !tried.contains(address));
                batch.truncate(DIAL_MAX_ADDRESSES - tried.len());
                tried.extend_from_slice(&batch);
                std::future::ready((!batch.is_empty()).then(|| dial(batch)))
            })
            .buffer_unordered(DIAL_MAX_ADDRESSES);
        futures::pin_mut!(attempts);
        let mut last_error = None;
        loop {
            match attempts.next().await {
                Some(Ok(connected)) => break connected,
                Some(Err(err)) => last_error = Some(err),
                None => {
                    return Err(last_error.unwrap_or_else(|| {
                        anyhow::anyhow!("no address of the host to try QUIC at")
                    }))
                }
            }
        }
    };
    // Preserve the names' configured order in the reconnect ticket,
    // without waiting for answers still outstanding when one connected.
    let ips = answers
        .into_iter()
        .flatten()
        .filter(|ip| tried.contains(&SocketAddr::new(*ip, server.port())))
        .collect::<Vec<_>>();
    let mut addresses = candidates(server, &ips, family);
    addresses.retain(|address| tried.contains(address));
    Ok((connected, addresses))
}

/// The addresses to try: the host's own, as looked up here, at the port
/// the server gave, where the server said it listens first. Where the
/// server said is its word, and the client sends there: taken only when
/// it is one of the host's own -- behind NAT it is an address of the
/// host's network, and on the client's it may be anyone's -- or when the
/// host's names could not be looked up, and then only as an address a
/// machine can be reached at.
fn candidates(server: SocketAddr, resolved: &[IpAddr], family: Family) -> Vec<SocketAddr> {
    let mut addresses = Vec::new();
    if resolved.contains(&server.ip()) || (resolved.is_empty() && reachable(&server.ip())) {
        addresses.push(server);
    }
    for ip in resolved {
        let address = SocketAddr::new(*ip, server.port());
        if !addresses.contains(&address) {
            addresses.push(address);
        }
    }
    addresses.retain(|address| family.allows(&address.ip()));
    addresses.truncate(thinkterm_quic::DIAL_MAX_ADDRESSES);
    addresses
}

/// Whether `ip` is an address another machine can be reached at.
fn reachable(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            !v4.is_unspecified()
                && !v4.is_loopback()
                && !v4.is_multicast()
                && !v4.is_broadcast()
                && !v4.is_link_local()
        }
        IpAddr::V6(v6) => {
            !v6.is_unspecified()
                && !v6.is_loopback()
                && !v6.is_multicast()
                && !v6.is_unicast_link_local()
                && v6.to_ipv4_mapped().is_none()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;
    use std::sync::Arc;

    fn config(pairs: &[(&str, &str)]) -> ConfigMap {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn domain() -> SshDomain {
        SshDomain {
            name: "SSHMUX:box".into(),
            remote_address: "box".into(),
            ..Default::default()
        }
    }

    /// A host of its own for each test: what QUIC failed for is kept for
    /// the whole process.
    fn target_for(test: &str) -> Target {
        Target {
            id: format!("{test}@box.example:22"),
            hosts: vec!["box.example".into()],
            family: Family::Any,
            network: Network::System,
        }
    }

    /// The same, through the built-in tailnet.
    fn tailnet_target_for(test: &str) -> Target {
        Target {
            id: format!("tailnet:{test}@box.example:22"),
            network: Network::Tailnet,
            ..target_for(test)
        }
    }

    /// The app's switch decides once used; untouched, the configuration
    /// does. Left untouched at the end, as the other tests expect.
    #[test]
    fn the_apps_switch_decides_quic_through_the_tailnet_once_used() {
        use std::sync::atomic::AtomicU8;
        static SAYS: AtomicU8 = AtomicU8::new(0);
        set_over_tailnet_preference(|| match SAYS.load(Ordering::Acquire) {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        });
        let configured = config::configuration().quic_over_tailnet;
        assert_eq!(over_tailnet(), configured);
        SAYS.store(2, Ordering::Release);
        assert!(over_tailnet());
        SAYS.store(1, Ordering::Release);
        assert!(!over_tailnet());
        SAYS.store(0, Ordering::Release);
        assert_eq!(over_tailnet(), configured);
    }

    #[test]
    fn a_host_through_the_tailnet_is_tried_only_where_that_is_said() {
        let through = config(&[
            ("hostname", "box.example"),
            ("user", "me"),
            (wezterm_ssh::NETWORK, "tailnet"),
            (wezterm_ssh::OTHER_ADDRESSES, "lan.example 192.0.2.7"),
        ]);
        assert!(target(SshQuic::Auto, false, &domain(), &through).is_none());
        let found = target(SshQuic::Auto, true, &domain(), &through).unwrap();
        // Its own: what it waits for, and what its server said, are not
        // the same host's reached otherwise.
        assert_eq!(found.id, "tailnet:me@box.example:22");
        assert_eq!(found.network, Network::Tailnet);
        // The node is asked about the one name; the other addresses are
        // the system network's.
        assert_eq!(found.hosts, ["box.example"]);
        assert!(target(SshQuic::Off, true, &domain(), &through).is_none());

        // Whatever else keeps a host on SSH keeps it there through the
        // tailnet too; and a WireGuard tunnel is not the tailnet.
        for (key, value) in [
            ("proxycommand", "nc %h %p"),
            ("proxyjump", "gate"),
            ("forwardagent", "yes"),
            ("bindaddress", "192.0.2.1"),
        ] {
            let mut way = through.clone();
            way.insert(key.to_string(), value.to_string());
            assert!(
                target(SshQuic::Auto, true, &domain(), &way).is_none(),
                "{}",
                key
            );
        }
        let wireguard = config(&[
            ("hostname", "box.example"),
            (wezterm_ssh::NETWORK, "wireguard"),
            (wezterm_ssh::WIREGUARD_TUNNEL, "office"),
        ]);
        assert!(target(SshQuic::Auto, true, &domain(), &wireguard).is_none());

        // Reached straight, the flag changes nothing.
        let plain = config(&[("hostname", "box.example"), ("user", "me")]);
        let straight = target(SshQuic::Auto, true, &domain(), &plain).unwrap();
        assert_eq!(straight.id, "me@box.example:22");
        assert_eq!(straight.network, Network::System);
    }

    #[test]
    fn the_tailnet_and_the_systems_network_wait_and_keep_tickets_apart() {
        let straight = target_for("apart");
        let through = tailnet_target_for("apart");
        assert_ne!(straight, through);
        through.failed(&anyhow::anyhow!("no"));
        assert!(!through.may_try());
        assert!(straight.may_try());
        through.succeeded(Instant::now() + BACKOFF_FIRST);

        // What the server said for one is not tried for the other.
        let client = Identity::generate().unwrap();
        let key = Identity::generate().unwrap().public_key().to_vec();
        let at: SocketAddr = "100.64.0.2:60001".parse().unwrap();
        let mut quic = holding(&client, ticket(&straight, &key, at));
        assert!(matches!(redial(&mut quic, &through), Redial::AskOverSsh));
        assert!(quic.ticket.is_none());
        let mut quic = holding(&client, ticket(&through, &key, at));
        assert!(matches!(redial(&mut quic, &straight), Redial::AskOverSsh));
        assert!(quic.ticket.is_none());
    }

    #[test]
    fn through_the_tailnet_the_route_is_the_one_address() {
        let at: SocketAddr = "100.64.0.2:60001".parse().unwrap();
        let other: SocketAddr = "100.64.0.3:60001".parse().unwrap();
        let through = tailnet_target_for("route");
        assert_eq!(
            through.route(&[at, other]).unwrap(),
            Route::Tailnet {
                host: "box.example",
                at
            }
        );
        assert!(through.route(&[]).is_err());
        let straight = target_for("route");
        assert_eq!(
            straight.route(&[at, other]).unwrap(),
            Route::System(&[at, other])
        );
    }

    #[test]
    fn a_host_reached_straight_is_tried_at_all_its_names() {
        let target = target(
            SshQuic::Auto,
            false,
            &domain(),
            &config(&[
                ("hostname", "box.example"),
                ("user", "me"),
                ("port", "2222"),
                (
                    wezterm_ssh::OTHER_ADDRESSES,
                    "lan.example lan.example:2222 [2001:db8::5]:22 2001:db8::6 box.example",
                ),
            ]),
        )
        .unwrap();
        assert_eq!(target.id, "me@box.example:2222");
        assert_eq!(
            target.hosts,
            ["box.example", "lan.example", "2001:db8::5", "2001:db8::6"]
        );
        assert_eq!(target.family, Family::Any);
    }

    #[test]
    fn a_host_reached_any_other_way_stays_on_ssh() {
        let plain = config(&[("hostname", "box.example")]);
        assert!(target(SshQuic::Off, false, &domain(), &plain).is_none());

        let mut proxied = domain();
        proxied.override_proxy_command = Some("nc box 22".into());
        assert!(target(SshQuic::Auto, false, &proxied, &plain).is_none());

        let mut jumped = domain();
        jumped.jump_hosts = vec![Default::default()];
        assert!(target(SshQuic::Auto, false, &jumped, &plain).is_none());

        for (key, value) in [
            ("proxycommand", "nc %h %p"),
            ("proxyjump", "gate"),
            ("forwardagent", "YES"),
            ("forwardagent", "/tmp/agent.sock"),
            ("forwardagent", "$MY_AGENT"),
            ("bindaddress", "192.0.2.1"),
            ("bindinterface", "eth1"),
            (wezterm_ssh::NETWORK, "tailnet"),
        ] {
            let way = config(&[("hostname", "box.example"), (key, value)]);
            assert!(
                target(SshQuic::Auto, false, &domain(), &way).is_none(),
                "{}",
                key
            );
        }
        // Said to be none, they are not there.
        let none = config(&[
            ("hostname", "box.example"),
            ("proxycommand", "none"),
            ("proxyjump", "none"),
            ("forwardagent", "False"),
        ]);
        assert!(target(SshQuic::Auto, false, &domain(), &none).is_some());
        assert!(target(SshQuic::Auto, false, &domain(), &config(&[])).is_none());
    }

    #[test]
    fn a_stalled_alternate_lookup_does_not_delay_a_working_primary() {
        let primary: SocketAddr = "198.51.100.9:60001".parse().unwrap();
        let lookups = IntoIterator::into_iter([Some(primary), None]).map(|address| async move {
            match address {
                Some(address) => Ok(vec![address]),
                None => std::future::pending().await,
            }
        });
        let start = Instant::now();
        let (winner, tried) = smol::block_on(dial_as_resolved(
            lookups,
            start + RESOLVE_TIMEOUT,
            primary,
            Family::Any,
            |batch| std::future::ready(Ok(batch[0])),
        ))
        .unwrap();
        assert_eq!(winner, primary);
        assert_eq!(tried, [primary]);
        assert!(start.elapsed() < HEAD_START);
    }

    #[test]
    fn later_dns_answers_start_while_an_earlier_dial_is_pending() {
        let primary: SocketAddr = "198.51.100.9:60001".parse().unwrap();
        let lan: SocketAddr = "192.0.2.9:60001".parse().unwrap();
        let v6: SocketAddr = "[2001:db8::9]:60001".parse().unwrap();
        // Release the next lookup only after the previous dial starts.
        let (start_primary, primary_ready) = smol::channel::bounded(1);
        let (start_v6, v6_ready) = smol::channel::bounded(1);
        let lookup = |address, ready: Option<smol::channel::Receiver<()>>| async move {
            if let Some(ready) = ready {
                ready.recv().await.unwrap();
            }
            Ok(vec![address])
        };
        let mut attempts = vec![];
        let (winner, tried) = smol::block_on(dial_as_resolved(
            [
                lookup(primary, Some(primary_ready)),
                lookup(lan, None),
                lookup(v6, Some(v6_ready)),
            ],
            Instant::now() + RESOLVE_TIMEOUT,
            primary,
            Family::Any,
            |batch| {
                attempts.extend_from_slice(&batch);
                let start_v6 = &start_v6;
                let start_primary = &start_primary;
                async move {
                    if batch[0] == lan {
                        start_v6.try_send(()).unwrap();
                        return std::future::pending().await;
                    }
                    if batch[0] == v6 {
                        start_primary.try_send(()).unwrap();
                        anyhow::bail!("unreachable");
                    }
                    Ok(batch[0])
                }
            },
        ))
        .unwrap();
        assert_eq!(winner, primary);
        assert_eq!(attempts, [lan, v6, primary]);
        assert_eq!(tried, [primary, lan, v6]);
    }

    #[test]
    fn a_blocked_dial_worker_cannot_hold_up_an_interactive_sign_in() {
        let (release, wait) = std::sync::mpsc::channel();
        let (late, received) = std::sync::mpsc::channel();
        let dialing = Dialing::start(
            "test-blocked",
            Duration::from_millis(80),
            move |_| {
                wait.recv_timeout(Duration::from_secs(3))?;
                Ok(())
            },
            move |result| late.send(result.is_ok()).unwrap(),
        );
        let absent: Option<fn() -> std::future::Ready<anyhow::Result<()>>> = None;
        let result = smol::block_on(race(&dialing, Duration::from_millis(20), absent));
        assert!(matches!(result, Raced::Neither(_, None)));
        drop(dialing);
        release.send(()).unwrap();
        assert!(received.recv_timeout(Duration::from_secs(2)).unwrap());
    }

    #[test]
    fn what_keeps_a_host_on_ssh_is_named_as_its_ssh_config_has_it() {
        for (key, value, named) in [
            ("proxyjump", "gate", "ProxyJump"),
            ("proxycommand", "nc %h %p", "ProxyCommand"),
            ("forwardagent", "yes", "ForwardAgent"),
            ("bindaddress", "192.0.2.1", "BindAddress"),
            ("bindinterface", "eth1", "BindInterface"),
        ] {
            let way = config(&[("hostname", "box.example"), (key, value)]);
            assert_eq!(kept_on_ssh_by(&way), Some(named), "{}", key);
        }
        let plain = config(&[("hostname", "box.example"), ("forwardagent", "no")]);
        assert_eq!(kept_on_ssh_by(&plain), None);
    }

    #[test]
    fn the_address_family_is_kept_to() {
        let v4 = config(&[("hostname", "box"), ("addressfamily", "inet")]);
        assert_eq!(
            target(SshQuic::Auto, false, &domain(), &v4).unwrap().family,
            Family::V4
        );
        let v6 = config(&[("hostname", "box"), ("addressfamily", "INET6")]);
        assert_eq!(
            target(SshQuic::Auto, false, &domain(), &v6).unwrap().family,
            Family::V6
        );

        let server: SocketAddr = "192.0.2.7:60001".parse().unwrap();
        let resolved: Vec<IpAddr> =
            vec!["192.0.2.7".parse().unwrap(), "2001:db8::7".parse().unwrap()];
        assert_eq!(
            candidates(server, &resolved, Family::V6),
            ["[2001:db8::7]:60001".parse::<SocketAddr>().unwrap()]
        );
    }

    #[test]
    fn where_the_server_says_comes_first_and_only_if_it_is_the_hosts() {
        let resolved: Vec<IpAddr> = vec![
            "198.51.100.9".parse().unwrap(),
            "192.0.2.7".parse().unwrap(),
        ];
        assert_eq!(
            candidates("192.0.2.7:60001".parse().unwrap(), &resolved, Family::Any),
            [
                "192.0.2.7:60001".parse::<SocketAddr>().unwrap(),
                "198.51.100.9:60001".parse().unwrap()
            ]
        );
        // Behind NAT, the host's own address on its network: on the
        // client's, that may be anyone's.
        let public: Vec<IpAddr> = vec!["198.51.100.9".parse().unwrap()];
        for elsewhere in [
            "10.0.0.5",
            "192.0.2.7",
            "127.0.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "169.254.1.1",
            "::1",
            "fe80::1",
            "::ffff:192.0.2.7",
        ] {
            let server = SocketAddr::new(elsewhere.parse().unwrap(), 60001);
            assert_eq!(
                candidates(server, &public, Family::Any),
                ["198.51.100.9:60001".parse::<SocketAddr>().unwrap()],
                "{}",
                elsewhere
            );
        }
        // With nothing looked up, the server's word is all there is, if
        // a machine can be reached there.
        assert_eq!(
            candidates("192.0.2.7:60001".parse().unwrap(), &[], Family::Any),
            ["192.0.2.7:60001".parse::<SocketAddr>().unwrap()]
        );
        for nowhere in [
            "127.0.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "169.254.1.1",
            "::1",
            "fe80::1",
            "::ffff:192.0.2.7",
        ] {
            let server = SocketAddr::new(nowhere.parse().unwrap(), 60001);
            assert!(
                candidates(server, &[], Family::Any).is_empty(),
                "{}",
                nowhere
            );
        }
        // A host that is this machine is reached at its loopback address.
        let local: Vec<IpAddr> = vec!["127.0.0.1".parse().unwrap()];
        assert_eq!(
            candidates("127.0.0.1:60001".parse().unwrap(), &local, Family::Any),
            ["127.0.0.1:60001".parse::<SocketAddr>().unwrap()]
        );
    }

    #[test]
    fn a_stalled_worker_cannot_hold_the_credentials_probe() {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port().to_string();
        let (session, _events) = wezterm_ssh::Session::connect(config(&[
            ("hostname", "127.0.0.1"),
            ("port", &port),
            ("user", "test"),
        ]))
        .unwrap();
        // The peer never answers the SSH handshake, so the worker can't
        // accept an exec request. Timing out must also retire the worker.
        let deadline = Instant::now() + Duration::from_millis(50);
        let err = fetch_creds(&session, "true", deadline).unwrap_err();
        assert!(err.is::<ExecTimedOut>());
        assert!(smol::block_on(session.exec("true", None)).is_err());
    }

    #[test]
    fn what_the_server_says_is_checked() {
        let key = Identity::generate().unwrap().public_key().to_vec();
        let creds = |server_key: Vec<u8>, address: &str, port: u16| GetQuicCredsResponse {
            server_key,
            address: address.into(),
            port,
            idle_lifetime_secs: 60,
        };
        assert_eq!(
            checked(&creds(key.clone(), "192.0.2.7", 60001)).unwrap(),
            "192.0.2.7:60001".parse().unwrap()
        );
        assert!(checked(&creds(vec![1, 2, 3], "192.0.2.7", 60001)).is_err());
        assert!(checked(&creds(key.clone(), "192.0.2.7", 0)).is_err());
        assert!(checked(&creds(key, "box.example", 60001)).is_err());
    }

    #[test]
    fn a_failure_waits_longer_each_time_and_a_success_forgets_them() {
        let mut hosts = Vec::new();
        let start = Instant::now();
        assert!(may_try_at(&hosts, "a", start));
        assert_eq!(note_failure(&mut hosts, "a", start), BACKOFF_FIRST);
        assert!(!may_try_at(&hosts, "a", start));
        // Another host is not held up.
        assert!(may_try_at(&hosts, "b", start));
        // Another connection failing meanwhile adds nothing.
        let minute = Duration::from_secs(60);
        assert_eq!(
            note_failure(&mut hosts, "a", start + minute),
            BACKOFF_FIRST - minute
        );
        // Once the wait is over, the next failure waits twice as long ...
        let mut now = start + BACKOFF_FIRST;
        assert!(may_try_at(&hosts, "a", now));
        assert_eq!(note_failure(&mut hosts, "a", now), BACKOFF_FIRST * 2);
        // ... up to the most.
        for _ in 0..16 {
            now += BACKOFF_MOST;
            note_failure(&mut hosts, "a", now);
        }
        assert_eq!(hosts.len(), 1);
        assert_eq!(hosts[0].1.backoff, BACKOFF_MOST);
    }

    #[test]
    fn only_so_many_hosts_are_kept_waiting() {
        let mut hosts = Vec::new();
        let start = Instant::now();
        for n in 0..RETRY_HOSTS {
            let at = start + Duration::from_secs(n as u64);
            note_failure(&mut hosts, &format!("host{n}"), at);
        }
        let now = start + Duration::from_secs(RETRY_HOSTS as u64);
        note_failure(&mut hosts, "one more", now);
        assert_eq!(hosts.len(), RETRY_HOSTS);
        // The one to be tried soonest made way.
        assert!(may_try_at(&hosts, "host0", now));
        assert!(!may_try_at(&hosts, "host1", now));
        assert!(!may_try_at(&hosts, "one more", now));
    }

    #[test]
    fn every_connection_to_a_host_waits_once_quic_failed_for_it() {
        let target = target_for("shared-wait");
        assert!(target.may_try());
        target.failed(&anyhow::anyhow!("no"));
        // Another connection's own, made from the same host's config.
        assert!(!target.clone().may_try());
        assert!(target_for("shared-wait-elsewhere").may_try());
        target.succeeded(Instant::now() + BACKOFF_FIRST);
        assert!(target.may_try());
    }

    fn ticket(target: &Target, server_key: &[u8], at: SocketAddr) -> Ticket {
        Ticket {
            target: target.clone(),
            server_key: server_key.to_vec(),
            addresses: vec![at],
            idle_lifetime: Duration::from_secs(60 * 60),
            good_until: Some(SystemTime::now() + Duration::from_secs(60)),
            rtt: Duration::from_millis(1),
        }
    }

    fn holding(identity: &Identity, ticket: Ticket) -> QuicClient {
        QuicClient {
            identity: Some(identity.clone()),
            ticket: Some(ticket),
            redial: true,
            unattended: false,
            dialed: None,
        }
    }

    /// A reconnect without SSH that signs in beside it never.
    fn redial(quic: &mut QuicClient, target: &Target) -> Redial<()> {
        quic.redial(target, || -> std::future::Ready<anyhow::Result<()>> {
            panic!("signed in beside a reconnect that is not to")
        })
    }

    #[test]
    fn a_ticket_past_its_time_or_for_another_host_is_not_tried() {
        let target = target_for("ticket-old");
        let client = Identity::generate().unwrap();
        let key = Identity::generate().unwrap().public_key().to_vec();
        let at: SocketAddr = "192.0.2.7:60001".parse().unwrap();

        let mut old = ticket(&target, &key, at);
        old.good_until = Some(SystemTime::now() - Duration::from_secs(1));
        let mut quic = holding(&client, old);
        assert!(matches!(redial(&mut quic, &target), Redial::AskOverSsh));
        assert!(quic.ticket.is_none());

        let elsewhere = ticket(&target_for("ticket-elsewhere"), &key, at);
        let mut quic = holding(&client, elsewhere);
        assert!(matches!(redial(&mut quic, &target), Redial::AskOverSsh));
        assert!(quic.ticket.is_none());
    }

    #[test]
    fn a_host_that_signs_in_each_time_is_not_redialed() {
        let target = target_for("ticket-signs-in");
        let client = Identity::generate().unwrap();
        let key = Identity::generate().unwrap().public_key().to_vec();
        let at: SocketAddr = "192.0.2.7:60001".parse().unwrap();
        let mut quic = holding(&client, ticket(&target, &key, at));
        quic.redial = false;
        assert!(matches!(redial(&mut quic, &target), Redial::AskOverSsh));
        // Kept: it is only not to be used this way.
        assert!(quic.ticket.is_some());
    }

    /// A host's QUIC listener on the loopback address, letting in the keys
    /// it is given and holding each connection until it ends. Opens UDP
    /// sockets: run in a network namespace of its own.
    struct Server {
        identity: Identity,
        endpoint: thinkterm_quic::Endpoint,
        at: SocketAddr,
        _accepting: smol::Task<()>,
    }

    impl Server {
        fn new(admit: &[&Identity]) -> Self {
            let identity = Identity::generate().unwrap();
            let admitted = Arc::new(thinkterm_quic::Admitted::new(Duration::from_secs(60 * 60)));
            for client in admit {
                admitted.admit(client.public_key()).unwrap();
            }
            let config = thinkterm_quic::server_config(&identity, admitted).unwrap();
            let (endpoint, port) =
                thinkterm_quic::bind_server(Ipv4Addr::LOCALHOST.into(), 0..=0, config).unwrap();
            let accepting = thinkterm_quic::spawn({
                let endpoint = endpoint.clone();
                async move {
                    while let Some(incoming) = endpoint.accept().await {
                        thinkterm_quic::spawn(async move {
                            if let Ok(connection) = incoming.await {
                                connection.closed().await;
                            }
                        })
                        .detach();
                    }
                }
            });
            Self {
                identity,
                endpoint,
                at: SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port),
                _accepting: accepting,
            }
        }

        fn ticket(&self, target: &Target) -> Ticket {
            ticket(target, self.identity.public_key(), self.at)
        }
    }

    #[test]
    fn a_reconnect_comes_back_without_ssh_while_the_server_keeps_the_key() {
        let target = target_for("redial-back");
        let client = Identity::generate().unwrap();
        let server = Server::new(&[&client]);
        let mut quic = holding(&client, server.ticket(&target));
        let Redial::Connected(_stream, dialed) = redial(&mut quic, &target) else {
            panic!("expected a QUIC connection");
        };
        assert_eq!(dialed.remote_address(), server.at);
        // Counted on while it lasts ...
        assert_eq!(quic.ticket.as_ref().unwrap().good_until, None);
        // ... and once it is over, for as long as the server keeps the key
        // from when it was last heard from.
        quic.connection_ended(MuxSession::Healthy {
            started: Instant::now(),
        });
        let until = quic.ticket.as_ref().unwrap().good_until.unwrap();
        let kept = Duration::from_secs(60 * 60) - TICKET_MARGIN;
        assert!(until <= SystemTime::now() + kept);
        assert!(until + Duration::from_secs(60) >= SystemTime::now() + kept);
        assert!(target.may_try());
    }

    /// What a stand-in for the tailnet's node carried: datagrams each way,
    /// and any for somewhere it was not asked to send to.
    #[cfg(unix)]
    #[derive(Default)]
    struct Carried {
        datagrams: std::sync::atomic::AtomicUsize,
        strays: std::sync::atomic::AtomicUsize,
    }

    /// A stand-in for the tailnet's node, as `wezterm_ssh::dial_datagrams`
    /// reaches it: it knows `box.example` at `server` alone, and carries
    /// datagrams to and from there over a UDP socket of this machine's,
    /// framed as the node frames them.
    #[cfg(unix)]
    fn stand_in_node(
        server: SocketAddr,
        carried: Arc<Carried>,
    ) -> Arc<wezterm_ssh::DatagramDialer> {
        Arc::new(
            move |host: &str, to: SocketAddr, _: Duration, _: &dyn Fn() -> bool| {
                use std::io::Write;
                if host != "box.example" || to != server {
                    return None;
                }
                let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
                let udp = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
                udp.set_read_timeout(Some(Duration::from_millis(50)))
                    .unwrap();
                let local = udp.local_addr().unwrap();
                let done = Arc::new(AtomicBool::new(false));
                let (mut reading, out, said) = (
                    ours.try_clone().unwrap(),
                    udp.try_clone().unwrap(),
                    Arc::clone(&carried),
                );
                let finished = Arc::clone(&done);
                std::thread::spawn(move || {
                    let (mut buf, mut chunk) = (Vec::new(), [0u8; 4096]);
                    while let Ok(n @ 1..) = reading.read(&mut chunk) {
                        buf.extend_from_slice(&chunk[..n]);
                        while let Ok(Some((dest, payload, used))) =
                            thinkterm_quic::relay::decode_frame(&buf)
                        {
                            if dest == server {
                                let _ = out.send_to(&buf[payload], dest);
                                said.datagrams.fetch_add(1, Ordering::AcqRel);
                            } else {
                                said.strays.fetch_add(1, Ordering::AcqRel);
                            }
                            buf.drain(..used);
                        }
                    }
                    finished.store(true, Ordering::Release);
                });
                let carried = Arc::clone(&carried);
                std::thread::spawn(move || {
                    let (mut writing, mut datagram, mut frame) = (ours, [0u8; 2048], Vec::new());
                    while !done.load(Ordering::Acquire) {
                        let Ok((n, from)) = udp.recv_from(&mut datagram) else {
                            continue;
                        };
                        frame.clear();
                        thinkterm_quic::relay::encode_frame(from, &datagram[..n], &mut frame)
                            .unwrap();
                        if writing.write_all(&frame).is_err() {
                            return;
                        }
                        carried.datagrams.fetch_add(1, Ordering::AcqRel);
                    }
                });
                Some(Ok((
                    socket2::Socket::from(std::os::fd::OwnedFd::from(theirs)),
                    local,
                )))
            },
        )
    }

    /// Unregisters the datagram dialer a test registered, however it ends.
    #[cfg(unix)]
    struct NoDatagramDialer;

    #[cfg(unix)]
    impl Drop for NoDatagramDialer {
        fn drop(&mut self) {
            wezterm_ssh::set_datagram_dialer(None);
        }
    }

    /// Through the tailnet, a reconnect goes by the node and nowhere else:
    /// with no node it is asked over SSH, though the server is a socket
    /// away on this machine's own network; the node sends only where it
    /// has the host; and through it the reconnect is back without SSH.
    #[cfg(unix)]
    #[test]
    fn a_reconnect_through_the_tailnet_goes_by_the_node_alone() {
        let target = tailnet_target_for("tailnet-redial");
        let client = Identity::generate().unwrap();
        let server = Server::new(&[&client]);
        let mut quic = holding(&client, server.ticket(&target));
        assert!(matches!(redial(&mut quic, &target), Redial::AskOverSsh));
        assert!(quic.ticket.is_some());

        let carried = Arc::new(Carried::default());
        wezterm_ssh::set_datagram_dialer(Some(stand_in_node(server.at, Arc::clone(&carried))));
        let _unregister = NoDatagramDialer;

        // Said to be at an address the node does not have for the host.
        let elsewhere = Server::new(&[&client]);
        let mut misled = holding(&client, elsewhere.ticket(&target));
        assert!(matches!(redial(&mut misled, &target), Redial::AskOverSsh));

        let Redial::Connected(_stream, dialed) = redial(&mut quic, &target) else {
            panic!("expected a QUIC connection through the node");
        };
        assert_eq!(dialed.remote_address(), server.at);
        // The handshake went both ways through it, and only to the server.
        assert!(carried.datagrams.load(Ordering::Acquire) >= 2);
        assert_eq!(carried.strays.load(Ordering::Acquire), 0);
        quic.connection_ended(MuxSession::Healthy {
            started: Instant::now(),
        });
        assert!(target.may_try());
    }

    #[test]
    fn a_server_that_turns_the_key_away_is_asked_again_over_ssh() {
        let target = target_for("redial-refused");
        let client = Identity::generate().unwrap();
        // Restarted, or past the key's time: it admits nobody.
        let server = Server::new(&[]);
        let mut quic = holding(&client, server.ticket(&target));
        assert!(matches!(redial(&mut quic, &target), Redial::AskOverSsh));
        assert!(quic.ticket.is_none());
        // Nothing wrong with QUIC itself: SSH asks for it again at once.
        assert!(target.may_try());
    }

    /// Asked over SSH, then; until that is through, what it said is kept,
    /// for a sign-in that does not get through either.
    #[test]
    fn a_server_that_does_not_answer_is_asked_over_ssh() {
        let target = target_for("redial-silent");
        let client = Identity::generate().unwrap();
        let key = Identity::generate().unwrap().public_key().to_vec();
        // Bound and never read, as a network that is not up yet looks.
        let silent = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let at = silent.local_addr().unwrap();
        let mut quic = holding(&client, ticket(&target, &key, at));
        let started = Instant::now();
        assert!(matches!(redial(&mut quic, &target), Redial::AskOverSsh));
        // Its whole time, with no sign-in beside it: the last one may have
        // needed someone to answer.
        assert!(started.elapsed() >= REDIAL_TIMEOUT);
        assert!(started.elapsed() < REDIAL_TIMEOUT + Duration::from_secs(2));
        assert!(quic.ticket.is_some());
        assert!(target.may_try());
    }

    #[test]
    fn a_long_reconnect_signs_in_beside_it_where_nobody_need_answer() {
        let target = target_for("redial-beside");
        let client = Identity::generate().unwrap();
        let key = Identity::generate().unwrap().public_key().to_vec();
        let silent = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let at = silent.local_addr().unwrap();
        let mut quic = holding(&client, ticket(&target, &key, at));
        quic.unattended = true;
        let head_start = quic.ticket.as_ref().unwrap().head_start();
        assert_eq!(head_start, HEAD_START);
        let started = Instant::now();
        let Redial::SignedIn(signed_in) = quic.redial(&target, || async {
            smol::Timer::after(Duration::from_millis(20)).await;
            anyhow::Ok("signed in")
        }) else {
            panic!("expected the sign-in beside it");
        };
        assert_eq!(signed_in, "signed in");
        // Begun once the head start was over, and done long before the
        // reconnect would have given up.
        let took = started.elapsed();
        assert!(took >= head_start, "{:?}", took);
        assert!(took < REDIAL_TIMEOUT, "{:?}", took);
        // Unanswered is not turned away: kept for SSH to replace.
        assert!(quic.ticket.is_some());
        assert!(target.may_try());

        // One that connects in its head start has nothing beside it.
        let server = Server::new(&[&client]);
        let mut quic = holding(&client, server.ticket(&target));
        quic.unattended = true;
        let Redial::Connected(_stream, dialed) =
            quic.redial(&target, || -> std::future::Ready<anyhow::Result<()>> {
                panic!("signed in beside a reconnect that connected at once")
            })
        else {
            panic!("expected a QUIC connection");
        };
        assert_eq!(dialed.remote_address(), server.at);
    }

    #[test]
    fn a_sign_in_beside_a_reconnect_that_connects_first_is_dropped() {
        let target = target_for("redial-beside-loses");
        let client = Identity::generate().unwrap();
        let server = Server::new(&[&client]);
        let mut quic = holding(&client, server.ticket(&target));
        quic.unattended = true;
        // A redial that takes past its head start: its first packets go
        // where nothing answers, and the server's address is tried too.
        let silent = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let ticket = quic.ticket.as_mut().unwrap();
        ticket.addresses = vec![silent.local_addr().unwrap()];
        let late = server.at;
        let dropped = Arc::new(AtomicBool::new(false));
        let started = Instant::now();
        let outcome = {
            let dropped = Arc::clone(&dropped);
            // The server is put where the redial goes once the sign-in has
            // started, which it then gets no further with.
            quic.redial(&target, move || {
                let to = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
                let relay = silent;
                std::thread::spawn(move || {
                    let mut buf = [0u8; 2048];
                    let mut from = None;
                    relay
                        .set_read_timeout(Some(Duration::from_millis(50)))
                        .unwrap();
                    to.set_read_timeout(Some(Duration::from_millis(50)))
                        .unwrap();
                    let until = Instant::now() + REDIAL_TIMEOUT;
                    while Instant::now() < until {
                        if let Ok((len, peer)) = relay.recv_from(&mut buf) {
                            from = Some(peer);
                            to.send_to(&buf[..len], late).ok();
                        }
                        if let (Ok((len, _)), Some(peer)) = (to.recv_from(&mut buf), from) {
                            relay.send_to(&buf[..len], peer).ok();
                        }
                    }
                });
                struct Dropped(Arc<AtomicBool>);
                impl Drop for Dropped {
                    fn drop(&mut self) {
                        self.0.store(true, Ordering::SeqCst);
                    }
                }
                let guard = Dropped(dropped);
                async move {
                    let _guard = guard;
                    std::future::pending::<anyhow::Result<()>>().await
                }
            })
        };
        let Redial::Connected(_stream, _dialed) = outcome else {
            panic!("expected the reconnect to win");
        };
        assert!(started.elapsed() >= HEAD_START);
        assert!(
            dropped.load(Ordering::SeqCst),
            "the sign-in was not dropped"
        );
    }

    #[test]
    fn a_reconnect_waits_its_round_trips_and_more() {
        let target = target_for("head-start");
        let key = Identity::generate().unwrap().public_key().to_vec();
        let at: SocketAddr = "192.0.2.7:60001".parse().unwrap();
        let mut ticket = ticket(&target, &key, at);
        for (rtt, head_start) in [
            (Duration::from_millis(1), HEAD_START),
            (Duration::from_millis(400), Duration::from_millis(1250)),
            (Duration::from_secs(2), REDIAL_TIMEOUT),
            (Duration::MAX, REDIAL_TIMEOUT),
        ] {
            ticket.rtt = rtt;
            assert_eq!(ticket.head_start(), head_start, "{:?}", rtt);
        }
    }

    #[test]
    fn only_a_sign_in_with_keys_that_asked_nothing_needs_nobody() {
        use AuthenticationMethod::{KeyboardInteractive, None as NoMethod, Password, PublicKey};
        let no_security_key = || false;
        assert!(needs_nobody(false, Some(&[PublicKey]), no_security_key));
        assert!(needs_nobody(false, Some(&[NoMethod]), no_security_key));
        assert!(needs_nobody(
            false,
            Some(&[NoMethod, PublicKey]),
            no_security_key
        ));
        // A passphrase, a host key to trust, or a stored password's answer.
        assert!(!needs_nobody(true, Some(&[PublicKey]), no_security_key));
        // A second factor, or a password.
        assert!(!needs_nobody(
            false,
            Some(&[PublicKey, KeyboardInteractive]),
            no_security_key
        ));
        assert!(!needs_nobody(
            false,
            Some(&[PublicKey, Password]),
            no_security_key
        ));
        // Not certain how.
        assert!(!needs_nobody(false, None, no_security_key));
        assert!(!needs_nobody(false, Some(&[]), no_security_key));
        // A security key waits for a touch.
        assert!(!needs_nobody(false, Some(&[PublicKey]), || true));
    }

    /// A dial for [`race`]: `outcome` after `after`, and what a race left
    /// behind of it noted in `late`.
    fn dial_after(
        after: Duration,
        outcome: anyhow::Result<u32>,
        late: &Arc<Mutex<Vec<String>>>,
    ) -> Dialing<u32> {
        let late = Arc::clone(late);
        Dialing::start(
            "test-dial",
            Duration::from_secs(5),
            move |_| {
                std::thread::sleep(after);
                outcome
            },
            move |left| {
                late.lock().unwrap().push(match left {
                    Ok(n) => format!("Ok({n})"),
                    Err(err) => format!("Err({err})"),
                })
            },
        )
    }

    /// Another way to the server for [`race`]: `outcome` after `after`,
    /// saying when it was started and whether it was dropped unfinished.
    fn way_after(
        after: Duration,
        outcome: anyhow::Result<&'static str>,
        started: &Arc<AtomicBool>,
        dropped: &Arc<AtomicBool>,
    ) -> impl FnOnce() -> futures::future::BoxFuture<'static, anyhow::Result<&'static str>> {
        let (started, dropped) = (Arc::clone(started), Arc::clone(dropped));
        move || {
            started.store(true, Ordering::SeqCst);
            struct Unfinished(Option<Arc<AtomicBool>>);
            impl Drop for Unfinished {
                fn drop(&mut self) {
                    if let Some(dropped) = self.0.take() {
                        dropped.store(true, Ordering::SeqCst);
                    }
                }
            }
            let mut unfinished = Unfinished(Some(dropped));
            Box::pin(async move {
                smol::Timer::after(after).await;
                unfinished.0.take();
                outcome
            })
        }
    }

    fn flags() -> (Arc<AtomicBool>, Arc<AtomicBool>, Arc<Mutex<Vec<String>>>) {
        (
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(Vec::new())),
        )
    }

    /// Waits for what `late` was handed, up to a few seconds.
    fn left_behind(late: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
        let until = Instant::now() + Duration::from_secs(5);
        while late.lock().unwrap().is_empty() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        late.lock().unwrap().clone()
    }

    #[test]
    fn a_dial_there_within_its_head_start_takes_no_other_way() {
        let (started, dropped, late) = flags();
        let dialing = dial_after(Duration::from_millis(10), Ok(1), &late);
        let way = way_after(Duration::ZERO, Ok("ssh"), &started, &dropped);
        let raced = smol::block_on(race(&dialing, Duration::from_millis(500), Some(way)));
        assert!(matches!(raced, Raced::Quic(1)));
        assert!(!started.load(Ordering::SeqCst));

        // Nor does one that fails by then: SSH carries it as ever.
        let dialing = dial_after(Duration::from_millis(10), Err(anyhow::anyhow!("no")), &late);
        let way = way_after(Duration::ZERO, Ok("ssh"), &started, &dropped);
        let raced = smol::block_on(race(&dialing, Duration::from_millis(500), Some(way)));
        assert!(matches!(raced, Raced::Neither(err, _) if err.to_string() == "no"));
        assert!(!started.load(Ordering::SeqCst));
        drop(dialing);
        assert!(late.lock().unwrap().is_empty());
    }

    #[test]
    fn a_silent_dial_has_the_other_way_taken_after_its_head_start() {
        let (started, dropped, late) = flags();
        let dialing = dial_after(Duration::from_millis(600), Ok(7), &late);
        let way = way_after(Duration::from_millis(50), Ok("ssh"), &started, &dropped);
        let at = Instant::now();
        let raced = smol::block_on(race(&dialing, Duration::from_millis(200), Some(way)));
        let took = at.elapsed();
        assert!(matches!(raced, Raced::Other("ssh", None)));
        assert!(took >= Duration::from_millis(250), "{:?}", took);
        assert!(took < Duration::from_millis(600), "{:?}", took);
        // The dial goes on, and what it comes to is left to `late`.
        drop(dialing);
        assert_eq!(left_behind(&late), ["Ok(7)"]);
    }

    #[test]
    fn a_dial_there_while_the_other_way_goes_wins_and_drops_it() {
        let (started, dropped, late) = flags();
        let dialing = dial_after(Duration::from_millis(300), Ok(1), &late);
        let way = way_after(Duration::from_secs(5), Ok("ssh"), &started, &dropped);
        let raced = smol::block_on(race(&dialing, Duration::from_millis(100), Some(way)));
        assert!(matches!(raced, Raced::Quic(1)));
        assert!(started.load(Ordering::SeqCst));
        assert!(dropped.load(Ordering::SeqCst));
        drop(dialing);
        assert!(late.lock().unwrap().is_empty());
    }

    #[test]
    fn each_way_failing_leaves_the_other_to_go_on() {
        // The dial fails while the other way goes.
        let (started, dropped, late) = flags();
        let dialing = dial_after(
            Duration::from_millis(150),
            Err(anyhow::anyhow!("no")),
            &late,
        );
        let way = way_after(Duration::from_millis(300), Ok("ssh"), &started, &dropped);
        let raced = smol::block_on(race(&dialing, Duration::from_millis(100), Some(way)));
        assert!(matches!(raced, Raced::Other("ssh", Some(err)) if err.to_string() == "no"));
        assert!(!dropped.load(Ordering::SeqCst));

        // The other way fails while the dial goes.
        let (started, dropped, late) = flags();
        let dialing = dial_after(Duration::from_millis(300), Ok(1), &late);
        let way = way_after(
            Duration::from_millis(10),
            Err(anyhow::anyhow!("refused")),
            &started,
            &dropped,
        );
        let raced = smol::block_on(race(&dialing, Duration::from_millis(100), Some(way)));
        assert!(matches!(raced, Raced::Quic(1)));

        // Both fail: the dial's failure is the one said.
        let dialing = dial_after(
            Duration::from_millis(300),
            Err(anyhow::anyhow!("no")),
            &late,
        );
        let way = way_after(
            Duration::from_millis(10),
            Err(anyhow::anyhow!("refused")),
            &started,
            &dropped,
        );
        let raced = smol::block_on(race(&dialing, Duration::from_millis(100), Some(way)));
        assert!(matches!(raced, Raced::Neither(err, _) if err.to_string() == "no"));
        drop(dialing);
        assert!(late.lock().unwrap().is_empty());
    }

    #[test]
    fn with_no_other_way_the_dial_goes_on_to_its_end() {
        let (_, _, late) = flags();
        let dialing = dial_after(Duration::from_millis(300), Ok(1), &late);
        let at = Instant::now();
        let raced = smol::block_on(race(
            &dialing,
            Duration::from_millis(100),
            None::<fn() -> std::future::Ready<anyhow::Result<()>>>,
        ));
        assert!(matches!(raced, Raced::Quic(1)));
        assert!(at.elapsed() >= Duration::from_millis(300));
    }

    #[test]
    fn what_a_dial_comes_to_is_handed_on_once_whenever_it_is_left() {
        // Left with its outcome unread.
        let (_, _, late) = flags();
        let dialing = dial_after(Duration::ZERO, Ok(3), &late);
        std::thread::sleep(Duration::from_millis(100));
        drop(dialing);
        assert_eq!(*late.lock().unwrap(), ["Ok(3)"]);

        // Left before it ends.
        let (_, _, late) = flags();
        let dialing = dial_after(
            Duration::from_millis(100),
            Err(anyhow::anyhow!("no")),
            &late,
        );
        drop(dialing);
        assert_eq!(left_behind(&late), ["Err(no)"]);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(late.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_fresh_stream_does_not_reset_a_failed_attach_backoff() {
        let target = target_for("attachment-backoff");
        let client = Identity::generate().unwrap();
        let server = Server::new(&[&client]);
        let retry = || {
            lock(&RETRY)
                .iter()
                .find(|(host, _)| host == &target.id)
                .map(|(_, entry)| entry.backoff)
        };
        for multiplier in [1, 2, 4] {
            let mut quic = holding(&client, server.ticket(&target));
            let Redial::Connected(_stream, _dialed) = redial(&mut quic, &target) else {
                panic!("expected to open a QUIC stream");
            };
            quic.connection_ended(MuxSession::Failed);
            assert_eq!(retry(), Some(BACKOFF_FIRST * multiplier));
            // Let this wait expire without spending minutes in the test.
            lock(&RETRY)
                .iter_mut()
                .find(|(host, _)| host == &target.id)
                .unwrap()
                .1
                .after = Instant::now();
        }
        let mut quic = holding(&client, server.ticket(&target));
        let Redial::Connected(_stream, _dialed) = redial(&mut quic, &target) else {
            panic!("expected to open a QUIC stream");
        };
        assert_eq!(retry(), Some(BACKOFF_FIRST * 4));
        quic.connection_ended(MuxSession::Healthy {
            started: Instant::now(),
        });
        assert_eq!(retry(), None);
    }

    #[test]
    fn a_cancelled_or_older_mux_session_cannot_erase_a_new_timeout() {
        let client = Identity::generate().unwrap();
        let server = Server::new(&[&client]);
        for outcome in [
            MuxSession::Abandoned,
            MuxSession::Healthy {
                started: Instant::now(),
            },
        ] {
            let target = target_for("pending-timeout");
            let mut quic = holding(&client, server.ticket(&target));
            let Redial::Connected(_stream, _dialed) = redial(&mut quic, &target) else {
                panic!("expected to open a QUIC stream");
            };
            target.failed(&anyhow::anyhow!("attach timed out"));
            quic.connection_ended(outcome);
            assert!(!target.may_try());
            target.succeeded(Instant::now() + BACKOFF_FIRST);
        }
    }

    #[test]
    fn a_mux_session_that_never_got_going_over_quic_sends_the_host_to_ssh() {
        let target = target_for("never-got-going");
        let client = Identity::generate().unwrap();
        let server = Server::new(&[&client]);
        let mut quic = holding(&client, server.ticket(&target));
        let Redial::Connected(_stream, dialed) = redial(&mut quic, &target) else {
            panic!("expected a QUIC connection");
        };
        quic.connection_ended(MuxSession::Failed);
        assert!(dialed.is_closed());
        assert!(quic.ticket.is_none());
        assert!(!target.may_try());
        // What it was is told once: the next connect has nothing left of it.
        quic.connection_ended(MuxSession::Healthy {
            started: Instant::now(),
        });
        assert!(!target.may_try());
        target.succeeded(Instant::now() + BACKOFF_FIRST);
    }

    #[test]
    fn the_end_of_the_session_kept_beside_quic_ends_quic_while_it_is_kept() {
        let target = target_for("kept-session");
        let client = Identity::generate().unwrap();
        let server = Server::new(&[&client]);
        for still_kept in [true, false] {
            let mut quic = holding(&client, server.ticket(&target));
            let Redial::Connected(_stream, dialed) = redial(&mut quic, &target) else {
                panic!("expected a QUIC connection");
            };
            let live = Arc::new(AtomicBool::new(still_kept));
            let (said, events) = smol::channel::bounded::<SessionEvent>(1);
            let (_suspect, suspected) = smol::channel::bounded(1);
            watch_kept_session(events, suspected, Arc::downgrade(&live), dialed.clone());
            // The session thread is gone, and its events with it.
            drop(said);
            let wait = if still_kept {
                Duration::from_secs(5)
            } else {
                Duration::from_millis(300)
            };
            let deadline = Instant::now() + wait;
            while !dialed.is_closed() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(dialed.is_closed(), still_kept);
            assert!(!live.load(Ordering::Acquire));
            dialed.close();
        }
    }

    #[test]
    fn a_kept_session_is_no_good_once_it_ended_or_a_channel_did_not_open() {
        type Events = (smol::channel::Sender<SessionEvent>, Receiver<SessionEvent>);
        let quic_up = || std::future::pending::<()>();
        let within = |future: std::pin::Pin<Box<dyn std::future::Future<Output = _>>>| {
            smol::block_on(smol::future::or(async { Some(future.await) }, async {
                smol::Timer::after(Duration::from_millis(100)).await;
                None
            }))
        };

        // Ended: its events end with it.
        let (said, events): Events = smol::channel::bounded(1);
        let (_suspect, suspected) = smol::channel::bounded(1);
        drop(said);
        let found = within(Box::pin(kept_session_failed(events, suspected, quic_up())));
        assert!(matches!(found, Some(Some(_))));

        // A channel on it did not open in time.
        let (_said, events): Events = smol::channel::bounded(1);
        let (suspect, suspected) = smol::channel::bounded(1);
        suspect.try_send(()).unwrap();
        let found = within(Box::pin(kept_session_failed(events, suspected, quic_up())));
        assert!(matches!(found, Some(Some(_))));

        // QUIC over first: the session goes with it, nothing to do.
        let (said, events): Events = smol::channel::bounded(1);
        let (suspect, suspected) = smol::channel::bounded(1);
        drop(said);
        suspect.try_send(()).unwrap();
        let found = within(Box::pin(kept_session_failed(events, suspected, async {})));
        assert_eq!(found, Some(None));

        // Whatever it says meanwhile is let by, and nobody left to say a
        // channel timed out is no news: still good.
        let (said, events): Events = smol::channel::bounded(1);
        let (suspect, suspected) = smol::channel::bounded(1);
        said.try_send(SessionEvent::Banner(None)).unwrap();
        drop(suspect);
        let found = within(Box::pin(kept_session_failed(events, suspected, quic_up())));
        assert_eq!(found, None);
        assert!(said.is_empty());
    }

    #[test]
    fn a_session_for_quic_shows_it_is_there_unless_its_config_says_how_often() {
        let mut unsaid = config(&[("hostname", "box.example")]);
        keep_alive(&mut unsaid);
        assert_eq!(
            unsaid.get("serveraliveinterval").map(String::as_str),
            Some(KEEP_ALIVE_SECS)
        );
        for said in ["0", "120"] {
            let mut config = config(&[("hostname", "box.example"), ("serveraliveinterval", said)]);
            keep_alive(&mut config);
            assert_eq!(
                config.get("serveraliveinterval").map(String::as_str),
                Some(said)
            );
        }
    }

    #[test]
    fn how_the_server_closed_says_what_is_left_of_what_it_said() {
        for (code, waits) in [
            (thinkterm_quic::CLOSE_GOING_AWAY, false),
            (thinkterm_quic::CLOSE_REFUSED, false),
            (thinkterm_quic::CLOSE_TURNED_OFF, true),
        ] {
            let target = target_for(&format!("closed-with-{code}"));
            let client = Identity::generate().unwrap();
            let server = Server::new(&[&client]);
            let mut quic = holding(&client, server.ticket(&target));
            let Redial::Connected(_stream, dialed) = redial(&mut quic, &target) else {
                panic!("expected a QUIC connection");
            };
            server.endpoint.close(code.into(), b"");
            let deadline = Instant::now() + Duration::from_secs(5);
            while !dialed.is_closed() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            // What the server said settles it, even before the session
            // got going: a server going away is no failure of QUIC's.
            quic.connection_ended(MuxSession::Failed);
            assert!(quic.ticket.is_none(), "{}", code);
            assert_eq!(target.may_try(), !waits, "{}", code);
        }
    }

    #[test]
    fn a_host_named_with_a_port_or_in_brackets_is_its_host() {
        assert_eq!(host_of("box").as_deref(), Some("box"));
        assert_eq!(host_of("box:2222").as_deref(), Some("box"));
        assert_eq!(host_of("[2001:db8::1]:22").as_deref(), Some("2001:db8::1"));
        assert_eq!(host_of("[2001:db8::1]").as_deref(), Some("2001:db8::1"));
        assert_eq!(host_of("2001:db8::1").as_deref(), Some("2001:db8::1"));
        assert_eq!(host_of("[2001:db8::1"), None);
        assert_eq!(host_of(":22"), None);
        assert_eq!(host_of(""), None);
    }
}
