//! The mux server's QUIC listener.
//!
//! A client signed in over SSH runs `thinkterm cli quic-creds` there with
//! its public key. That reaches this server over the unix socket
//! (`GetQuicCreds`, refused from anywhere else), and [`admit`] lets the key
//! in, listens on the address the SSH connection arrived at, and answers
//! with the port and the server's own public key, over that same SSH
//! session. The client then connects, each end checking the other's key in
//! the handshake (see `thinkterm_quic`), and each stream it opens is a mux
//! connection like one over the unix socket -- but from off the machine,
//! so with what a TLS client may do ([`ConnectionPeer::Quic`]).
//!
//! All of it is in memory: the server's key, the keys it admitted, the
//! ports. A key is forgotten a day after its last connection closed (see
//! [`IDLE_LIFETIME`]), and once no key is left the ports close and the
//! server's key goes with them. `quic_server.enabled = false` closes it
//! all at once, connections included; so does the server going away
//! ([`shut_down`]), which its clients are told of.
//!
//! A client that came in to this machine's sshd through the built-in
//! tailnet's node (`thinkterm tailnet up --serve-ssh`) is one sshd sees on
//! loopback: the node hands it each connection there. The node says where
//! such a one came in (`wezterm_ssh::TailnetArrivals`), and the server
//! listens for its QUIC through the node too, at this machine's address in
//! the tailnet, the datagrams coming over a local stream with the address
//! each came from (`thinkterm_quic::relay`). Nothing of it goes through
//! this machine's own network.

use crate::sessionhandler::ConnectionPeer;
use codec::GetQuicCredsResponse;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use thinkterm_quic::{Admitted, Connection, Endpoint, Identity, QuicStream, Relay};

/// How long a client's key stays admitted with no connection open: a
/// laptop closed for the night comes back without signing in again.
pub const IDLE_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);

/// How often keys past their lifetime are forgotten.
const SWEEP_EVERY: Duration = Duration::from_secs(60);

/// Handshakes under way at one listener. Past `RETRY_FROM` of them, a new
/// one first has to show it receives at the address it sends from (a
/// Retry: one round trip more, and nothing kept for it meanwhile). Past
/// `PER_SOURCE` from one source that showed so -- an IPv4 address, or an
/// IPv6 /64 -- that source's next is turned away; past `REFUSE_FROM` in
/// all, anyone's.
const RETRY_FROM: usize = 4;
const PER_SOURCE: usize = 4;
const REFUSE_FROM: usize = 64;

/// How long a handshake may take, from its first packet.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a connection may go without a stream before it is closed, and
/// how often that is looked at.
const STREAMLESS_LIMIT: Duration = Duration::from_secs(60);
const STREAMLESS_CHECK: Duration = Duration::from_secs(15);

/// The most addresses the server listens at at once. Past it, the one
/// with no client on it that was used longest ago makes way.
const MAX_ADDRESSES: usize = 8;

/// How long a server going away waits for the word to go out to its
/// clients.
const GOING_AWAY_GRACE: Duration = Duration::from_millis(250);

/// The listener, while there is one.
struct Listening {
    /// Told apart from a listener started after this one stopped.
    generation: u64,
    identity: Identity,
    admitted: Arc<Admitted>,
    listeners: HashMap<Way, Listener>,
}

/// Where a listener is: an address of this machine's own network, or this
/// machine's address in the built-in tailnet, through its node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Way {
    System(IpAddr),
    Tailnet(IpAddr),
}

impl Way {
    fn ip(self) -> IpAddr {
        match self {
            Self::System(ip) | Self::Tailnet(ip) => ip,
        }
    }

    /// The listener at `port`, as the log names it.
    fn at(self, port: u16) -> String {
        match self {
            Self::System(ip) => SocketAddr::new(ip, port).to_string(),
            Self::Tailnet(ip) => format!("{} in the tailnet", SocketAddr::new(ip, port)),
        }
    }
}

/// One address listened at.
struct Listener {
    endpoint: Endpoint,
    port: u16,
    /// When a key was last admitted there, or a connection to it ended, by
    /// the clock admitted keys' idle time is counted in: one that goes on
    /// while the machine sleeps.
    used: Arc<Mutex<Duration>>,
    /// Through the tailnet: told apart from a listener there since, and
    /// dropped with the listener, which lets go of its relay (see
    /// `gone_with_relay`).
    through: Option<(u64, smol::channel::Sender<()>)>,
}

impl Listener {
    fn has_clients(&self) -> bool {
        self.endpoint.open_connections() > 0
    }

    fn last_used(&self) -> Duration {
        *lock(&self.used)
    }

    /// How long it has gone unused.
    fn unused_for(&self) -> Duration {
        thinkterm_quic::idle_clock().saturating_sub(self.last_used())
    }
}

static LISTENING: Mutex<Option<Listening>> = Mutex::new(None);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static CONFIG_WATCH: OnceLock<config::ConfigSubscription> = OnceLock::new();

fn listening() -> MutexGuard<'static, Option<Listening>> {
    lock(&LISTENING)
}

/// What the locks here guard is whole after any one statement.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Told apart, the listeners through the tailnet.
static THROUGH: AtomicU64 = AtomicU64::new(0);

/// Lets `client_key` in over QUIC, listening at `address` -- an address of
/// this machine, where the client's SSH connection arrived from
/// `ssh_from` -- unless the server already is, and says where and as whom.
/// One that arrived on loopback from the tailnet's node is listened for
/// through the node, at this machine's address in the tailnet, where the
/// configuration lets QUIC through the tailnet (`quic_server.over_tailnet`,
/// on by default).
pub fn admit(
    client_key: &[u8],
    address: &str,
    ssh_from: &str,
) -> anyhow::Result<GetQuicCredsResponse> {
    admit_by(client_key, address, ssh_from, &|config| {
        config.quic_server.over_tailnet
    })
}

/// How many times admitting goes back to the tailnet's node -- to ask
/// where a connection came in, or to open a port -- as the settings or the
/// listener change meanwhile. Past that, the client stays on SSH this time.
const ADMIT_TRIES: usize = 4;

/// `admit`, `over_tailnet` saying of a configuration whether QUIC may go
/// through the tailnet (`quic_server.over_tailnet`).
///
/// What the node is asked waits on another process: never with the
/// listener's lock held, which a reload waits for with the configuration's
/// held, and everything that reads the configuration with it. So the node
/// is asked with the lock let go of, as the settings say then, and what it
/// said is used only if the settings, looked at again under the lock, still
/// say so, and nothing it was asked for has changed: a reload in between
/// has closed whatever its settings no longer let in, and must not find it
/// open again after.
fn admit_by(
    client_key: &[u8],
    address: &str,
    ssh_from: &str,
    over_tailnet: &dyn Fn(&config::Config) -> bool,
) -> anyhow::Result<GetQuicCredsResponse> {
    anyhow::ensure!(
        thinkterm_quic::is_public_key(client_key),
        "that is not a client key ThinkTerm makes"
    );
    let ip = listen_address(address)?;
    watch_config();

    let found = |through: bool| (through, way_in(ip, ssh_from, through));
    let mut way = found(over_tailnet(&config::configuration()));
    let mut opened = None;
    for _ in 0..ADMIT_TRIES {
        let (mut guard, config) = settled();
        let through = over_tailnet(&config);
        if way.0 != through {
            drop(guard);
            way = found(through);
            continue;
        }
        match admit_under_lock(
            &mut guard,
            &config.quic_server,
            client_key,
            way.1,
            &mut opened,
        )? {
            Admit::Done(creds) => return Ok(creds),
            Admit::Open {
                at,
                ports,
                server_config,
                generation,
            } => {
                drop(guard);
                let (endpoint, port, relay) = listen_through_tailnet(at, ports, server_config)?;
                opened = Some(Opened {
                    generation,
                    at,
                    port,
                    endpoint,
                    relay: Some(relay),
                });
            }
        }
    }
    anyhow::bail!("the settings kept changing while QUIC was being set up")
}

/// The listener, locked, and the configuration as it is while the lock is
/// held. A reload takes the lock to apply, the configuration's lock held:
/// that one is not waited for here with this one held, but the
/// configuration read again until it is still the one in effect once this
/// one is taken.
fn settled() -> (MutexGuard<'static, Option<Listening>>, config::ConfigHandle) {
    loop {
        let config = config::configuration();
        let guard = listening();
        if config.generation() == config::configuration_generation() {
            return (guard, config);
        }
    }
}

/// What admitting comes to with the listener's lock held.
enum Admit {
    Done(GetQuicCredsResponse),
    /// A port to open at `at` in the tailnet first, for the listener of
    /// `generation`, its lock let go of.
    Open {
        at: IpAddr,
        ports: std::ops::RangeInclusive<u16>,
        server_config: thinkterm_quic::ServerConfig,
        generation: u64,
    },
}

/// A port opened through the tailnet's node, the listener's lock let go
/// of; closed, and the port let go of, unless it is kept.
struct Opened {
    /// The listener it was opened for: its key, its keys let in.
    generation: u64,
    at: IpAddr,
    port: u16,
    endpoint: Endpoint,
    /// Until it is kept.
    relay: Option<Arc<Relay>>,
}

impl Opened {
    /// Kept, as the listener at `at` in the tailnet.
    fn keep(mut self) -> (Endpoint, u16, Arc<Relay>) {
        let relay = self.relay.take().expect("kept once");
        (self.endpoint.clone(), self.port, relay)
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        if self.relay.is_some() {
            self.endpoint
                .close(thinkterm_quic::CLOSE_GOING_AWAY.into(), b"");
            log::info!(
                "QUIC: closed {} again: the settings or the listener changed while \
                 the node opened it",
                Way::Tailnet(self.at).at(self.port)
            );
        }
    }
}

/// `admit_by` with the listener's lock held, as `settings` say, letting
/// `client_key` in at `way`; where the listener is to be through the
/// tailnet and has yet to be, with the port `opened` for it if that still
/// fits.
fn admit_under_lock(
    guard: &mut Option<Listening>,
    settings: &config::QuicServer,
    client_key: &[u8],
    way: Way,
    opened: &mut Option<Opened>,
) -> anyhow::Result<Admit> {
    anyhow::ensure!(
        settings.enabled,
        "QUIC is turned off on this host (quic_server.enabled)"
    );
    settings.validate_ports()?;
    if guard.is_none() {
        let generation = GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
        *guard = Some(Listening {
            generation,
            identity: Identity::generate()?,
            admitted: Arc::new(Admitted::new(IDLE_LIFETIME)),
            listeners: HashMap::new(),
        });
        thinkterm_quic::spawn(sweep(generation)).detach();
    }
    let state = guard.as_mut().expect("made just above");
    let ports = settings.min_port..=settings.max_port;
    let port = match state.listeners.get(&way) {
        Some(listener) => {
            *lock(&listener.used) = thinkterm_quic::idle_clock();
            listener.port
        }
        None => {
            // Another listener makes way only once this one is in hand: one
            // that cannot be made takes no other's place.
            let full = state.listeners.len() >= MAX_ADDRESSES;
            if full && used_longest_ago(&state.listeners).is_none() {
                anyhow::bail!("QUIC has clients at {MAX_ADDRESSES} addresses already");
            }
            let (endpoint, port, through) = match way {
                Way::System(ip) => {
                    let config = thinkterm_quic::server_config(
                        &state.identity,
                        Arc::clone(&state.admitted),
                    )?;
                    let (endpoint, port) = thinkterm_quic::bind_server(ip, ports, config)?;
                    if full {
                        if let Err(err) = make_way(&mut state.listeners) {
                            endpoint.close(thinkterm_quic::CLOSE_GOING_AWAY.into(), b"");
                            return Err(err);
                        }
                    }
                    (endpoint, port, None)
                }
                Way::Tailnet(at) => {
                    let fits = opened.as_ref().is_some_and(|opened| {
                        opened.generation == state.generation
                            && opened.at == at
                            && ports.contains(&opened.port)
                    });
                    if !fits {
                        *opened = None;
                        let server_config = thinkterm_quic::server_config(
                            &state.identity,
                            Arc::clone(&state.admitted),
                        )?;
                        return Ok(Admit::Open {
                            at,
                            ports,
                            server_config,
                            generation: state.generation,
                        });
                    }
                    if full {
                        // Failing, the port opened is closed with it.
                        make_way(&mut state.listeners)?;
                    }
                    let (endpoint, port, relay) = opened.take().expect("fits").keep();
                    let id = THROUGH.fetch_add(1, Ordering::AcqRel);
                    let (kept, dropped) = smol::channel::bounded(1);
                    thinkterm_quic::spawn(gone_with_relay(
                        relay,
                        dropped,
                        state.generation,
                        way,
                        id,
                    ))
                    .detach();
                    (endpoint, port, Some((id, kept)))
                }
            };
            log::info!("QUIC: listening at {}", way.at(port));
            let used = Arc::new(Mutex::new(thinkterm_quic::idle_clock()));
            thinkterm_quic::spawn(accept(
                endpoint.clone(),
                Arc::clone(&state.admitted),
                Arc::clone(&used),
            ))
            .detach();
            state.listeners.insert(
                way,
                Listener {
                    endpoint,
                    port,
                    used,
                    through,
                },
            );
            port
        }
    };
    // Opened for a way another admission has opened since.
    *opened = None;
    state.admitted.admit(client_key)?;
    log::info!(
        "QUIC: admitted client key …{} at {}",
        thinkterm_quic::key_tail(client_key),
        way.at(port)
    );
    Ok(Admit::Done(GetQuicCredsResponse {
        server_key: state.identity.public_key().to_vec(),
        address: way.ip().to_string(),
        port,
        idle_lifetime_secs: IDLE_LIFETIME.as_secs(),
    }))
}

/// Where to listen for a client whose SSH connection arrived at `ip`, from
/// `ssh_from` as its session names it: through the tailnet's node, at this
/// machine's address there, when that is where it came in -- on loopback,
/// handed over by the node -- and `over_tailnet` lets it; else at `ip`
/// itself.
fn way_in(ip: IpAddr, ssh_from: &str, over_tailnet: bool) -> Way {
    if !ip.is_loopback() || !over_tailnet {
        return Way::System(ip);
    }
    let Ok(from) = ssh_from.trim().parse::<SocketAddr>() else {
        return Way::System(ip);
    };
    // As the node made it, to IPv4's loopback first.
    let from = match from.ip() {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(IpAddr::V4(v4), from.port()),
            None => from,
        },
        IpAddr::V4(_) => from,
    };
    match wezterm_ssh::tailnet_arrivals().and_then(|arrivals| arrivals.arrival(from)) {
        Some((at, client)) => {
            log::info!("QUIC: the SSH connection from {from} came in from {client} in the tailnet");
            Way::Tailnet(at.ip())
        }
        None => Way::System(ip),
    }
}

/// A server endpoint at `ip` in the tailnet, at the first port of `ports`
/// that its node has free, and that port; and the relay its datagrams go
/// through.
fn listen_through_tailnet(
    ip: IpAddr,
    ports: std::ops::RangeInclusive<u16>,
    config: thinkterm_quic::ServerConfig,
) -> anyhow::Result<(Endpoint, u16, Arc<Relay>)> {
    let arrivals = wezterm_ssh::tailnet_arrivals()
        .ok_or_else(|| anyhow::anyhow!("this server takes no QUIC in through the tailnet"))?;
    let (socket, local) = arrivals.listen(ip, ports)?;
    let relay = Relay::start(socket.into(), local, None)?;
    let endpoint = thinkterm_quic::serve_through(Arc::clone(&relay), config)?;
    Ok((endpoint, local.port(), relay))
}

/// Once `relay` ends -- the tailnet's node gone, or the process holding it
/// -- nothing comes or goes through the listener `id` at `way` again: it is
/// put away, and a client signed in again over SSH is listened for anew.
/// Lets go of the relay once the listener is put away otherwise
/// (`dropped`), so its port in the tailnet is let go of with it.
async fn gone_with_relay(
    relay: Arc<Relay>,
    dropped: smol::channel::Receiver<()>,
    generation: u64,
    way: Way,
    id: u64,
) {
    let ended = smol::future::or(
        async {
            relay.ended().await;
            true
        },
        async {
            let _ = dropped.recv().await;
            false
        },
    )
    .await;
    if !ended {
        return;
    }
    let mut guard = listening();
    let Some(state) = guard
        .as_mut()
        .filter(|state| state.generation == generation)
    else {
        return;
    };
    if !state
        .listeners
        .get(&way)
        .is_some_and(|listener| listener.through.as_ref().is_some_and(|(of, _)| *of == id))
    {
        return;
    }
    if let Some(listener) = state.listeners.remove(&way) {
        listener
            .endpoint
            .close(thinkterm_quic::CLOSE_GOING_AWAY.into(), b"");
        log::info!(
            "QUIC: stopped listening at {}: the tailnet's node went",
            way.at(listener.port)
        );
    }
}

/// Of the listeners with no client on them, the one used longest ago.
fn used_longest_ago(listeners: &HashMap<Way, Listener>) -> Option<Way> {
    listeners
        .iter()
        .filter(|(_, listener)| !listener.has_clients())
        .min_by_key(|(_, listener)| listener.last_used())
        .map(|(way, _)| *way)
}

/// Makes room for one more address: of the listeners with no client on
/// them, the one used longest ago goes. A client with what it said goes
/// back through SSH, to the address it arrives at then. With a client on
/// every one, there is no room.
fn make_way(listeners: &mut HashMap<Way, Listener>) -> anyhow::Result<()> {
    let Some(way) = used_longest_ago(listeners) else {
        anyhow::bail!("QUIC has clients at {MAX_ADDRESSES} addresses already");
    };
    if let Some(listener) = listeners.remove(&way) {
        listener
            .endpoint
            .close(thinkterm_quic::CLOSE_GOING_AWAY.into(), b"");
        log::info!(
            "QUIC: stopped listening at {}, to listen at another address",
            way.at(listener.port)
        );
    }
    Ok(())
}

/// Where the server listens now.
#[cfg(test)]
pub(crate) fn listening_at() -> Vec<SocketAddr> {
    listening().as_ref().map_or_else(Vec::new, |state| {
        state
            .listeners
            .iter()
            .map(|(way, listener)| SocketAddr::new(way.ip(), listener.port))
            .collect()
    })
}

/// Where the server listens through the tailnet now.
#[cfg(all(test, unix))]
fn listening_in_tailnet() -> Vec<SocketAddr> {
    listening().as_ref().map_or_else(Vec::new, |state| {
        state
            .listeners
            .iter()
            .filter(|(way, _)| matches!(way, Way::Tailnet(_)))
            .map(|(way, listener)| SocketAddr::new(way.ip(), listener.port))
            .collect()
    })
}

/// QUIC turned off: stops listening, closes every QUIC connection, and
/// forgets every key and the server's own. Their clients go back to SSH,
/// and leave QUIC alone for a while.
pub fn stop(why: &str) {
    let taken = listening().take();
    close(taken, thinkterm_quic::CLOSE_TURNED_OFF, why);
}

/// The server is going away: stopping, or handing its sessions to a newer
/// one, which knows nothing of these keys. Its QUIC clients are told so,
/// and go back to SSH at once, which finds whichever server is there then.
/// Waits a moment for the word to go out, rather than leave them to find
/// out by hearing nothing for as long as a connection may be quiet.
pub fn shut_down() {
    let taken = listening().take();
    let endpoints = close(
        taken,
        thinkterm_quic::CLOSE_GOING_AWAY,
        "the server is going away",
    );
    if endpoints.is_empty() {
        return;
    }
    smol::block_on(smol::future::or(
        async {
            for endpoint in &endpoints {
                endpoint.wait_idle().await;
            }
        },
        async {
            smol::Timer::after(GOING_AWAY_GRACE).await;
        },
    ));
}

/// Closes what `taken` listens at, with `code`, and forgets its keys; the
/// endpoints, for waiting on.
fn close(taken: Option<Listening>, code: u32, why: &str) -> Vec<Endpoint> {
    let Some(state) = taken else {
        return Vec::new();
    };
    state.admitted.clear();
    state
        .listeners
        .into_iter()
        .map(|(way, listener)| {
            listener.endpoint.close(code.into(), why.as_bytes());
            log::info!(
                "QUIC: stopped listening at {}: {why}",
                way.at(listener.port)
            );
            listener.endpoint
        })
        .collect()
}

/// The address to listen at for a client that reached this machine's SSH
/// at `address`: one of this machine's own, as the SSH server saw it.
fn listen_address(address: &str) -> anyhow::Result<IpAddr> {
    let ip: IpAddr = address
        .trim()
        .parse()
        .map_err(|_| anyhow::anyhow!("{address:?} is not an IP address to listen at"))?;
    // An IPv4 connection to a socket that takes both kinds.
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        IpAddr::V4(_) => ip,
    };
    let broadcast = matches!(ip, IpAddr::V4(v4) if v4.is_broadcast());
    anyhow::ensure!(
        !ip.is_unspecified() && !ip.is_multicast() && !broadcast,
        "{ip} is not one address of this machine's"
    );
    Ok(ip)
}

/// Apply each reload before the next can re-enable a revoked listener.
fn watch_config() {
    CONFIG_WATCH.get_or_init(|| {
        config::subscribe_to_config_reload_with_config(|config| {
            reloaded(&config.quic_server);
            true
        })
    });
}

/// Applies a reload of `settings`. QUIC kept off the tailnet
/// (`over_tailnet`) closes what listens through its node, and the
/// connections there: their clients go back to SSH, through the tailnet as
/// before, and leave QUIC alone for a while. What listens at this
/// machine's own addresses stays, and its clients with it.
fn reloaded(settings: &config::QuicServer) {
    let mut guard = listening();
    if !settings.enabled {
        let taken = guard.take();
        drop(guard);
        close(
            taken,
            thinkterm_quic::CLOSE_TURNED_OFF,
            "quic_server.enabled was turned off",
        );
        return;
    }
    let Some(state) = guard.as_mut() else {
        return;
    };
    let ports = settings.min_port..=settings.max_port;
    state.listeners.retain(|way, listener| {
        let why = if matches!(way, Way::Tailnet(_)) && !settings.over_tailnet {
            let why = "quic_server.over_tailnet was turned off";
            listener
                .endpoint
                .close(thinkterm_quic::CLOSE_TURNED_OFF.into(), why.as_bytes());
            why.to_string()
        } else if !ports.contains(&listener.port) {
            listener
                .endpoint
                .close(thinkterm_quic::CLOSE_GOING_AWAY.into(), b"");
            format!(
                "quic_server's ports are {}-{} now",
                ports.start(),
                ports.end()
            )
        } else {
            return true;
        };
        log::info!(
            "QUIC: stopped listening at {}: {why}",
            way.at(listener.port)
        );
        false
    });
}

/// Every [`SWEEP_EVERY`], forgets the keys past their lifetime, and stops
/// listening at an address with nobody on it that has not been used for
/// as long; once no key is left, nobody can connect, and the listener
/// stops.
async fn sweep(generation: u64) {
    loop {
        smol::Timer::after(SWEEP_EVERY).await;
        // Taken under the same lock the sweep looked under: a key admitted
        // in between would otherwise be closed out as it arrived.
        let taken = {
            let mut guard = listening();
            match guard.as_mut() {
                Some(state) if state.generation == generation => {
                    if state.admitted.sweep() > 0 {
                        state.listeners.retain(|way, listener| {
                            let unused =
                                !listener.has_clients() && listener.unused_for() >= IDLE_LIFETIME;
                            if unused {
                                listener
                                    .endpoint
                                    .close(thinkterm_quic::CLOSE_GOING_AWAY.into(), b"");
                                log::info!(
                                    "QUIC: stopped listening at {}: unused for a day",
                                    way.at(listener.port)
                                );
                            }
                            !unused
                        });
                        continue;
                    }
                    guard.take()
                }
                // Stopped, or another listener since.
                _ => return,
            }
        };
        close(
            taken,
            thinkterm_quic::CLOSE_GOING_AWAY,
            "no client keys left",
        );
        return;
    }
}

/// The handshakes under way at a listener.
#[derive(Debug, Default)]
struct UnderWay {
    total: usize,
    /// Those from sources that showed they receive where they send from.
    by_source: HashMap<IpAddr, usize>,
}

/// What becomes of a connection attempt.
enum Admission {
    Refuse,
    Retry,
    Take(Handshake),
}

/// Counts a handshake as under way while it lives.
struct Handshake {
    under_way: Arc<Mutex<UnderWay>>,
    source: Option<IpAddr>,
}

impl Drop for Handshake {
    fn drop(&mut self) {
        let mut under_way = lock(&self.under_way);
        under_way.total = under_way.total.saturating_sub(1);
        if let Some(source) = self.source {
            if let Some(count) = under_way.by_source.get_mut(&source) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    under_way.by_source.remove(&source);
                }
            }
        }
    }
}

/// Decides on an attempt from `from`, which has shown it receives there
/// (`validated`) or not, and may be asked to (`may_retry`).
///
/// One that has not shown it is counted in all only: its address may be
/// anyone's, and counted against that address, a stranger could shut a
/// client out by sending in its name.
fn admission(
    under_way: &Arc<Mutex<UnderWay>>,
    from: SocketAddr,
    validated: bool,
    may_retry: bool,
) -> Admission {
    let mut counts = lock(under_way);
    if counts.total >= REFUSE_FROM {
        return Admission::Refuse;
    }
    let source = if validated {
        let source = source_of(from.ip());
        let count = counts.by_source.entry(source).or_default();
        if *count >= PER_SOURCE {
            return Admission::Refuse;
        }
        *count += 1;
        Some(source)
    } else {
        if counts.total >= RETRY_FROM && may_retry {
            // Answered by the endpoint itself, with nothing kept: a client
            // that is where it says comes back with the token.
            return Admission::Retry;
        }
        None
    };
    counts.total += 1;
    Admission::Take(Handshake {
        under_way: Arc::clone(under_way),
        source,
    })
}

/// Where an attempt comes from, as attempts are counted: an IPv4 address,
/// or an IPv6 /64, all of which one machine may have.
fn source_of(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => {
                let mut octets = v6.octets();
                octets[8..].fill(0);
                IpAddr::V6(octets.into())
            }
        },
        IpAddr::V4(_) => ip,
    }
}

/// Takes the connections that arrive at `endpoint` until it closes,
/// noting in `used` when each ends.
async fn accept(endpoint: Endpoint, admitted: Arc<Admitted>, used: Arc<Mutex<Duration>>) {
    let under_way = Arc::new(Mutex::new(UnderWay::default()));
    while let Some(incoming) = endpoint.accept().await {
        let handshake = match admission(
            &under_way,
            incoming.remote_address(),
            incoming.remote_address_validated(),
            incoming.may_retry(),
        ) {
            Admission::Refuse => {
                incoming.refuse();
                continue;
            }
            Admission::Retry => {
                let _ = incoming.retry();
                continue;
            }
            Admission::Take(handshake) => handshake,
        };
        let admitted = Arc::clone(&admitted);
        let used = Arc::clone(&used);
        thinkterm_quic::spawn(async move {
            let remote = incoming.remote_address();
            let connecting = match incoming.accept() {
                Ok(connecting) => connecting,
                Err(err) => {
                    log::debug!("QUIC: could not take a connection from {remote}: {err}");
                    return;
                }
            };
            let connection = smol::future::or(
                async { connecting.await.map_err(anyhow::Error::from) },
                async {
                    smol::Timer::after(HANDSHAKE_TIMEOUT).await;
                    Err(anyhow::anyhow!("no handshake within {HANDSHAKE_TIMEOUT:?}"))
                },
            )
            .await;
            drop(handshake);
            match connection {
                Ok(connection) => {
                    serve(connection, &admitted).await;
                    *lock(&used) = thinkterm_quic::idle_clock();
                }
                // A client whose key was not admitted, or anything else on
                // the internet that sent a packet: neither is news.
                Err(err) => log::debug!("QUIC: no connection from {remote}: {err:#}"),
            }
        })
        .detach();
    }
}

/// While a client's connection is open, its key stays admitted.
struct Live<'a> {
    admitted: &'a Admitted,
    key: &'a [u8],
}

impl Drop for Live<'_> {
    fn drop(&mut self) {
        self.admitted.disconnected(self.key);
    }
}

/// Counts a stream as open while it lives.
struct OpenStream(Arc<AtomicUsize>);

impl Drop for OpenStream {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Runs a client's connection: each stream it opens is a mux connection
/// of its own.
async fn serve(connection: Connection, admitted: &Admitted) {
    let remote = connection.remote_address();
    let Some(key) = thinkterm_quic::peer_key(&connection) else {
        connection.close(thinkterm_quic::CLOSE_REFUSED.into(), b"");
        return;
    };
    // The handshake checked the key; it may have been forgotten since.
    if !admitted.connected(&key) {
        connection.close(thinkterm_quic::CLOSE_REFUSED.into(), b"");
        return;
    }
    let _live = Live {
        admitted,
        key: &key,
    };
    let tail = thinkterm_quic::key_tail(&key);
    log::info!("QUIC: client …{tail} connected from {remote}");

    let open = Arc::new(AtomicUsize::new(0));
    let mut streamless_since = Some(Instant::now());
    loop {
        let next = smol::future::or(async { Some(connection.accept_bi().await) }, async {
            smol::Timer::after(STREAMLESS_CHECK).await;
            None
        })
        .await;
        match next {
            Some(Ok((send, recv))) => {
                streamless_since = None;
                open.fetch_add(1, Ordering::AcqRel);
                let counted = OpenStream(Arc::clone(&open));
                let stream = QuicStream::new(connection.clone(), send, recv);
                crate::connections::spawn(async move {
                    let _counted = counted;
                    if let Err(err) =
                        crate::dispatch::process_stream(stream, ConnectionPeer::Quic).await
                    {
                        log::warn!("QUIC client from {remote}: {err:#}");
                    }
                });
            }
            Some(Err(err)) => {
                log::info!("QUIC: client …{tail} from {remote} went: {err}");
                return;
            }
            None if open.load(Ordering::Acquire) > 0 => streamless_since = None,
            None => {
                let since = *streamless_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= STREAMLESS_LIMIT {
                    log::info!("QUIC: client …{tail} from {remote} left nothing open; closing");
                    connection.close(thinkterm_quic::CLOSE_DONE.into(), b"");
                    return;
                }
            }
        }
    }
}

/// Tests that start the listener, or look at whether there is one, take
/// turns: there is one per process.
#[cfg(test)]
pub(crate) static TEST_TURN: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    /// Stops the listener however a test ends, so that the next finds
    /// none.
    struct StopAfter;

    impl Drop for StopAfter {
        fn drop(&mut self) {
            stop("the test is over");
        }
    }

    const WITHIN: Duration = Duration::from_secs(5);

    #[test]
    fn waiting_for_quic_admission_does_not_block_the_connection_worker() {
        use crate::sessionhandler::{PduSender, SessionHandler};
        use codec::{DecodedPdu, Pdu};

        let _turn = TEST_TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let _stop = StopAfter;
        let mux = Arc::new(mux::Mux::new(None));
        mux::Mux::set_mux(&mux);
        let _executor = promise::spawn::SimpleExecutor::new();
        let (tx, rx) = std::sync::mpsc::channel();
        // Stall admission at the listener lock. A worker must still be
        // free to answer a ping while the blocking work is pending.
        let guard = listening();
        let worker = std::thread::spawn(move || {
            let mut handler = SessionHandler::new(PduSender::new(move |reply| {
                if reply.serial >= 2 {
                    tx.send(reply).unwrap();
                }
                Ok(())
            }));
            handler.process_one(DecodedPdu {
                serial: 1,
                pdu: Pdu::SetClientId(codec::SetClientId {
                    client_id: mux::client::generate_client_id(),
                    is_proxy: false,
                }),
            });
            handler.process_one(DecodedPdu {
                serial: 2,
                pdu: Pdu::GetQuicCreds(codec::GetQuicCreds {
                    client_key: Identity::generate().unwrap().public_key().to_vec(),
                    address: "127.0.0.1".into(),
                    ssh_from: String::new(),
                }),
            });
            handler.process_one(DecodedPdu {
                serial: 3,
                pdu: Pdu::Ping(codec::Ping {}),
            });
        });
        let first = rx.recv_timeout(WITHIN);
        drop(guard);
        worker.join().unwrap();
        assert!(matches!(
            first,
            Ok(DecodedPdu {
                serial: 3,
                pdu: Pdu::Pong(_)
            })
        ));
        assert!(matches!(
            rx.recv_timeout(WITHIN),
            Ok(DecodedPdu {
                serial: 2,
                pdu: Pdu::GetQuicCredsResponse(_)
            })
        ));
    }

    fn dial(
        client: &Identity,
        server_key: &[u8],
        at: SocketAddr,
    ) -> anyhow::Result<thinkterm_quic::Dialed> {
        smol::block_on(thinkterm_quic::dial(client, server_key, &[at], WITHIN))
    }

    /// How `dialed` was closed by the server, once it has been.
    fn closed_with(dialed: &thinkterm_quic::Dialed) -> Option<u32> {
        let deadline = Instant::now() + WITHIN;
        while !dialed.is_closed() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        dialed
            .close_reason()
            .as_ref()
            .and_then(thinkterm_quic::closed_by_peer_with)
    }

    #[test]
    fn an_admitted_key_gets_in_until_quic_is_turned_off() {
        let _turn = TEST_TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let _stop = StopAfter;
        let client = Identity::generate().unwrap();
        let stranger = Identity::generate().unwrap();
        let creds = admit(client.public_key(), "127.0.0.1", "").unwrap();
        assert_eq!(creds.address, "127.0.0.1");
        assert_eq!(creds.idle_lifetime_secs, IDLE_LIFETIME.as_secs());
        let at = SocketAddr::new(creds.address.parse().unwrap(), creds.port);
        assert_eq!(listening_at(), [at]);
        // Asked again: the same port, as the same server.
        let again = admit(client.public_key(), "127.0.0.1", "").unwrap();
        assert_eq!(again.port, creds.port);
        assert_eq!(again.server_key, creds.server_key);
        assert!(admit(b"not a key", "127.0.0.1", "").is_err());

        let dialed = dial(&client, &creds.server_key, at).unwrap();
        let refused = dial(&stranger, &creds.server_key, at).unwrap_err();
        assert!(thinkterm_quic::refused(&refused), "{:#}", refused);

        // Going away, the server says so, and forgets everything.
        shut_down();
        assert_eq!(closed_with(&dialed), Some(thinkterm_quic::CLOSE_GOING_AWAY));
        assert!(listening_at().is_empty());
        // Refused while the closed port drains, unanswered once it is gone.
        assert!(smol::block_on(thinkterm_quic::dial(
            &client,
            &creds.server_key,
            &[at],
            Duration::from_secs(1),
        ))
        .is_err());

        // Let in again, by a new server; then turned off.
        let creds = admit(client.public_key(), "127.0.0.1", "").unwrap();
        let at = SocketAddr::new(creds.address.parse().unwrap(), creds.port);
        let dialed = dial(&client, &creds.server_key, at).unwrap();
        reloaded(&config::QuicServer {
            enabled: false,
            ..Default::default()
        });
        reloaded(&config::QuicServer::default());
        assert_eq!(closed_with(&dialed), Some(thinkterm_quic::CLOSE_TURNED_OFF));
        assert!(listening_at().is_empty());
    }

    /// The whole of 127.0.0.0/8 is this machine's on Linux; elsewhere only
    /// 127.0.0.1 is, unless set up.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_address_used_longest_ago_makes_way_for_another() {
        let _turn = TEST_TURN.lock().unwrap_or_else(PoisonError::into_inner);
        let _stop = StopAfter;
        let client = Identity::generate().unwrap();
        let address = |n: u8| format!("127.0.0.{n}");
        for n in 1..=MAX_ADDRESSES as u8 {
            admit(client.public_key(), &address(n), "").unwrap();
        }
        assert_eq!(listening_at().len(), MAX_ADDRESSES);
        // Used again, the first is no longer the one used longest ago.
        admit(client.public_key(), &address(1), "").unwrap();
        // An address this machine does not have, from the range kept for
        // documentation: it cannot be listened at, and takes no other's
        // place.
        assert!(admit(client.public_key(), "192.0.2.7", "").is_err());
        let ips: Vec<IpAddr> = listening_at().iter().map(SocketAddr::ip).collect();
        assert_eq!(ips.len(), MAX_ADDRESSES);
        assert!(ips.contains(&"127.0.0.2".parse().unwrap()));
        let ninth = admit(client.public_key(), &address(9), "").unwrap();
        let ips: Vec<IpAddr> = listening_at().iter().map(SocketAddr::ip).collect();
        assert_eq!(ips.len(), MAX_ADDRESSES);
        assert!(ips.contains(&"127.0.0.1".parse().unwrap()));
        assert!(!ips.contains(&"127.0.0.2".parse().unwrap()));
        assert!(ips.contains(&"127.0.0.9".parse().unwrap()));

        // With a client at every one, there is no room.
        let dialed: Vec<_> = listening_at()
            .into_iter()
            .map(|at| dial(&client, &ninth.server_key, at).unwrap())
            .collect();
        assert!(admit(client.public_key(), &address(10), "").is_err());
        drop(dialed);
    }

    #[test]
    fn handshakes_are_capped_by_source_once_it_is_known() {
        let under_way = Arc::new(Mutex::new(UnderWay::default()));
        let from = |text: &str| -> SocketAddr { text.parse().unwrap() };
        let take =
            |at: SocketAddr, validated: bool| match admission(&under_way, at, validated, true) {
                Admission::Take(handshake) => Ok(handshake),
                Admission::Retry => Err("retry"),
                Admission::Refuse => Err("refuse"),
            };

        // Unproven attempts, from anywhere, are taken up to RETRY_FROM in
        // all; then each is asked to prove its address.
        let unproven: Vec<_> = (0..RETRY_FROM)
            .map(|n| take(from(&format!("192.0.2.{n}:4000")), false).unwrap())
            .collect();
        assert_eq!(take(from("192.0.2.200:4000"), false).err(), Some("retry"));
        // Sent in a client's name, they count nothing against it.
        let client = from("198.51.100.7:5000");
        let mut proven: Vec<_> = (0..PER_SOURCE)
            .map(|_| take(client, true).unwrap())
            .collect();
        assert_eq!(take(client, true).err(), Some("refuse"));
        // A source is an IPv6 /64: another address in it is the same one.
        let six: Vec<_> = (0..PER_SOURCE)
            .map(|n| take(from(&format!("[2001:db8::{n}]:5000")), true).unwrap())
            .collect();
        assert_eq!(
            take(from("[2001:db8::ffff:1]:5000"), true).err(),
            Some("refuse")
        );
        assert!(take(from("[2001:db8:0:1::1]:5000"), true).is_ok());
        // One finishing makes room for its source again.
        proven.pop();
        proven.push(take(client, true).unwrap());

        drop((unproven, proven, six));
        let counts = lock(&under_way);
        assert_eq!(counts.total, 0, "{:?}", *counts);
        assert!(counts.by_source.is_empty(), "{:?}", *counts);
        drop(counts);

        // Past REFUSE_FROM in all, anyone is turned away.
        let many: Vec<_> = (0..REFUSE_FROM)
            .map(|n| take(from(&format!("203.0.113.{n}:6000")), true).unwrap())
            .collect();
        assert_eq!(take(from("198.51.100.99:6000"), true).err(), Some("refuse"));
        drop(many);
    }

    #[test]
    fn only_one_of_this_machines_addresses_is_listened_at() {
        assert_eq!(
            listen_address("192.0.2.7").unwrap(),
            "192.0.2.7".parse::<IpAddr>().unwrap()
        );
        assert_eq!(
            listen_address(" 2001:db8::1 ").unwrap(),
            "2001:db8::1".parse::<IpAddr>().unwrap()
        );
        // As an IPv6 socket names an IPv4 client.
        assert_eq!(
            listen_address("::ffff:192.0.2.7").unwrap(),
            "192.0.2.7".parse::<IpAddr>().unwrap()
        );
        for refused in [
            "0.0.0.0",
            "::",
            "255.255.255.255",
            "224.0.0.1",
            "ff02::1",
            "example.com",
            "192.0.2.7:22",
            "fe80::1%eth0",
            "",
        ] {
            assert!(listen_address(refused).is_err(), "{}", refused);
        }
    }

    #[cfg(unix)]
    mod through_the_tailnet {
        use super::*;
        use std::io::{Read, Write};
        use std::net::Shutdown;
        use std::os::fd::OwnedFd;
        use std::os::unix::net::UnixStream;
        use std::sync::atomic::AtomicBool;
        use thinkterm_quic::relay::{decode_frame, encode_frame};

        /// The settings as they are by default, but QUIC kept off the
        /// tailnet.
        fn kept_off_the_tailnet() -> config::QuicServer {
            config::QuicServer {
                over_tailnet: false,
                ..Default::default()
            }
        }

        fn server_ip() -> IpAddr {
            "100.64.0.2".parse().unwrap()
        }

        fn client_addr() -> SocketAddr {
            "100.64.0.1:51234".parse().unwrap()
        }

        /// Where the node reaches sshd from, as sshd names the client.
        fn handed_from() -> SocketAddr {
            "127.0.0.1:40000".parse().unwrap()
        }

        /// Carries the frames `from` sends to `to_addr` over to `to`, as
        /// sent from `from_addr`, until either stream ends.
        fn carry(
            mut from: UnixStream,
            mut to: UnixStream,
            from_addr: SocketAddr,
            to_addr: SocketAddr,
        ) {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut chunk = vec![0u8; 64 * 1024];
                loop {
                    match from.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                    let mut start = 0;
                    while let Ok(Some((dest, datagram, used))) = decode_frame(&buf[start..]) {
                        if dest == to_addr {
                            let mut out = Vec::new();
                            encode_frame(from_addr, &buf[start..][datagram], &mut out).unwrap();
                            if to.write_all(&out).is_err() {
                                return;
                            }
                        }
                        start += used;
                    }
                    buf.drain(..start);
                }
                let _ = to.shutdown(Shutdown::Both);
            });
        }

        /// An ask of the stand-in, held until the test lets it go.
        struct Hold {
            came: std::sync::mpsc::Sender<()>,
            go: std::sync::mpsc::Receiver<()>,
        }

        impl Hold {
            /// The hold, where the test hears that the ask came, and
            /// where it lets it go.
            fn new() -> (
                Self,
                std::sync::mpsc::Receiver<()>,
                std::sync::mpsc::Sender<()>,
            ) {
                let (came, heard) = std::sync::mpsc::channel();
                let (let_go, go) = std::sync::mpsc::channel();
                (Self { came, go }, heard, let_go)
            }

            fn wait(self) {
                let _ = self.came.send(());
                let _ = self.go.recv();
            }
        }

        /// A stand-in for the tailnet's node: the SSH connection sshd
        /// has from `handed_from` came in from the client, and a listener's
        /// datagrams go to and from the client's end of its network.
        #[derive(Default)]
        struct StandIn {
            client_end: Mutex<Option<UnixStream>>,
            /// The node's end of the listener's stream.
            listener_end: Mutex<Option<UnixStream>>,
            /// The next ask of where a connection came in, held.
            hold_arrival: Mutex<Option<Hold>>,
            /// The next ask for a port, held before it is opened.
            hold_listen: Mutex<Option<Hold>>,
            /// How many ports it was asked for.
            listens: AtomicUsize,
        }

        impl wezterm_ssh::TailnetArrivals for StandIn {
            fn arrival(&self, from: SocketAddr) -> Option<(SocketAddr, SocketAddr)> {
                let hold = self.hold_arrival.lock().unwrap().take();
                if let Some(hold) = hold {
                    hold.wait();
                }
                (from == handed_from()).then(|| (SocketAddr::new(server_ip(), 22), client_addr()))
            }

            fn listen(
                &self,
                ip: IpAddr,
                ports: std::ops::RangeInclusive<u16>,
            ) -> anyhow::Result<(socket2::Socket, SocketAddr)> {
                self.listens.fetch_add(1, Ordering::AcqRel);
                let hold = self.hold_listen.lock().unwrap().take();
                if let Some(hold) = hold {
                    hold.wait();
                }
                anyhow::ensure!(ip == server_ip(), "not this node's address");
                let at = SocketAddr::new(ip, *ports.start());
                let (listener, node_listener) = UnixStream::pair()?;
                let (client, node_client) = UnixStream::pair()?;
                carry(
                    node_client.try_clone()?,
                    node_listener.try_clone()?,
                    client_addr(),
                    at,
                );
                carry(node_listener.try_clone()?, node_client, at, client_addr());
                *self.client_end.lock().unwrap() = Some(client);
                *self.listener_end.lock().unwrap() = Some(node_listener);
                Ok((socket2::Socket::from(OwnedFd::from(listener)), at))
            }
        }

        /// Takes the stand-in away however a test ends.
        struct Unregister;

        impl Drop for Unregister {
            fn drop(&mut self) {
                wezterm_ssh::set_tailnet_arrivals(None);
            }
        }

        #[test]
        fn a_client_that_came_through_the_tailnet_is_listened_for_through_it() {
            let _turn = TEST_TURN.lock().unwrap_or_else(PoisonError::into_inner);
            let _stop = StopAfter;
            let node = Arc::new(StandIn::default());
            wezterm_ssh::set_tailnet_arrivals(Some(Arc::clone(&node) as _));
            let _unregister = Unregister;
            let client = Identity::generate().unwrap();

            // Kept off the tailnet: like anyone else on loopback.
            let unasked = admit_by(
                client.public_key(),
                "127.0.0.1",
                &handed_from().to_string(),
                &|_: &config::Config| false,
            )
            .unwrap();
            assert_eq!(unasked.address, "127.0.0.1");
            assert!(listening_in_tailnet().is_empty());

            // As configured by default: listened for through it.
            let creds =
                admit(client.public_key(), "127.0.0.1", &handed_from().to_string()).unwrap();
            assert_eq!(creds.address, server_ip().to_string());
            let at = SocketAddr::new(server_ip(), creds.port);
            assert_eq!(listening_in_tailnet(), [at]);
            let relay = Relay::start(
                OwnedFd::from(node.client_end.lock().unwrap().take().unwrap()),
                client_addr(),
                Some(at),
            )
            .unwrap();
            let dialed = smol::block_on(thinkterm_quic::dial_through(
                &client,
                &creds.server_key,
                relay,
                at,
                WITHIN,
            ))
            .unwrap();
            assert_eq!(dialed.remote_address(), at);
            // Asked again: the same port, as the same server.
            let again =
                admit(client.public_key(), "127.0.0.1", &handed_from().to_string()).unwrap();
            assert_eq!(
                (again.address, again.port),
                (creds.address.clone(), creds.port)
            );

            // Anyone else on loopback is this machine's own, as ever.
            let own = admit(client.public_key(), "127.0.0.1", "127.0.0.1:40001").unwrap();
            assert_eq!(own.address, "127.0.0.1");
            assert_eq!(listening_at().len(), 2);

            // The node goes: so does what listens through it.
            node.listener_end
                .lock()
                .unwrap()
                .take()
                .unwrap()
                .shutdown(Shutdown::Both)
                .unwrap();
            let deadline = Instant::now() + WITHIN;
            while !listening_in_tailnet().is_empty() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(listening_in_tailnet().is_empty());
            assert_eq!(listening_at().len(), 1, "this machine's own stays");
            drop(dialed);
        }

        /// The client's end of the port the stand-in opened last, dialed
        /// as `client` with what the server answered.
        fn dial_in(
            node: &StandIn,
            client: &Identity,
            creds: &GetQuicCredsResponse,
        ) -> thinkterm_quic::Dialed {
            let at = SocketAddr::new(server_ip(), creds.port);
            let relay = Relay::start(
                OwnedFd::from(node.client_end.lock().unwrap().take().unwrap()),
                client_addr(),
                Some(at),
            )
            .unwrap();
            smol::block_on(thinkterm_quic::dial_through(
                client,
                &creds.server_key,
                relay,
                at,
                WITHIN,
            ))
            .unwrap()
        }

        #[test]
        fn quic_kept_off_the_tailnet_closes_only_what_listens_through_it() {
            let _turn = TEST_TURN.lock().unwrap_or_else(PoisonError::into_inner);
            let _stop = StopAfter;
            let node = Arc::new(StandIn::default());
            wezterm_ssh::set_tailnet_arrivals(Some(Arc::clone(&node) as _));
            let _unregister = Unregister;
            let on = AtomicBool::new(true);
            let over_tailnet = |_: &config::Config| on.load(Ordering::Acquire);
            let client = Identity::generate().unwrap();
            let through = || {
                admit_by(
                    client.public_key(),
                    "127.0.0.1",
                    &handed_from().to_string(),
                    &over_tailnet,
                )
                .unwrap()
            };

            // Both kinds at once: through the tailnet, and at an address
            // of this machine's own.
            let creds = through();
            assert_eq!(creds.address, server_ip().to_string());
            let in_tailnet = dial_in(&node, &client, &creds);
            let own = admit_by(
                client.public_key(),
                "127.0.0.1",
                "127.0.0.1:40001",
                &over_tailnet,
            )
            .unwrap();
            let own_at = SocketAddr::new(own.address.parse().unwrap(), own.port);
            let at_own = dial(&client, &own.server_key, own_at).unwrap();
            assert_eq!(listening_at().len(), 2);

            // Kept off the tailnet: what listens through it closes, with
            // its clients, who leave QUIC alone for a while; the rest stays.
            on.store(false, Ordering::Release);
            reloaded(&kept_off_the_tailnet());
            assert_eq!(
                closed_with(&in_tailnet),
                Some(thinkterm_quic::CLOSE_TURNED_OFF)
            );
            assert!(listening_in_tailnet().is_empty());
            assert_eq!(listening_at(), [own_at]);
            assert!(!at_own.is_closed());
            // Signed in through the tailnet meanwhile: told the loopback
            // address, which no client takes, as with it off from the
            // start.
            assert_eq!(through().address, "127.0.0.1");
            assert!(listening_in_tailnet().is_empty());
            assert_eq!(node.listens.load(Ordering::Acquire), 1);

            // Let through again: nothing opens by itself, and the next to
            // sign in connects through it anew, to the same server.
            on.store(true, Ordering::Release);
            reloaded(&config::QuicServer::default());
            assert!(listening_in_tailnet().is_empty());
            let again = through();
            assert_eq!(again.address, server_ip().to_string());
            assert_eq!(again.server_key, creds.server_key);
            let renewed = dial_in(&node, &client, &again);
            assert_eq!(
                renewed.remote_address(),
                SocketAddr::new(server_ip(), again.port)
            );
            assert_eq!(listening_at().len(), 2);
            assert!(!at_own.is_closed());
            assert!(!renewed.is_closed());
        }

        /// Admits a new client key as one that came in through the tailnet,
        /// on a thread of its own, QUIC let through it while `on`.
        fn admitting(
            on: &Arc<AtomicBool>,
        ) -> std::thread::JoinHandle<anyhow::Result<GetQuicCredsResponse>> {
            let on = Arc::clone(on);
            let client = Identity::generate().unwrap();
            std::thread::spawn(move || {
                let over_tailnet = |_: &config::Config| on.load(Ordering::Acquire);
                admit_by(
                    client.public_key(),
                    "127.0.0.1",
                    &handed_from().to_string(),
                    &over_tailnet,
                )
            })
        }

        #[test]
        fn a_reload_while_the_node_says_where_ssh_came_in_opens_nothing_through_it() {
            let _turn = TEST_TURN.lock().unwrap_or_else(PoisonError::into_inner);
            let _stop = StopAfter;
            let node = Arc::new(StandIn::default());
            let (hold, came, go) = Hold::new();
            *node.hold_arrival.lock().unwrap() = Some(hold);
            wezterm_ssh::set_tailnet_arrivals(Some(Arc::clone(&node) as _));
            let _unregister = Unregister;
            let on = Arc::new(AtomicBool::new(true));
            let admitting = admitting(&on);
            came.recv_timeout(WITHIN).unwrap();
            on.store(false, Ordering::Release);
            reloaded(&kept_off_the_tailnet());
            go.send(()).unwrap();
            let creds = admitting.join().unwrap().unwrap();
            assert_eq!(creds.address, "127.0.0.1");
            assert!(listening_in_tailnet().is_empty());
            assert_eq!(node.listens.load(Ordering::Acquire), 0);
        }

        #[test]
        fn a_reload_while_the_node_opens_a_port_keeps_nothing_it_opened() {
            let _turn = TEST_TURN.lock().unwrap_or_else(PoisonError::into_inner);
            let _stop = StopAfter;
            let node = Arc::new(StandIn::default());
            let (hold, came, go) = Hold::new();
            *node.hold_listen.lock().unwrap() = Some(hold);
            wezterm_ssh::set_tailnet_arrivals(Some(Arc::clone(&node) as _));
            let _unregister = Unregister;
            let on = Arc::new(AtomicBool::new(true));
            let admitting = admitting(&on);
            came.recv_timeout(WITHIN).unwrap();
            on.store(false, Ordering::Release);
            // Applied while the node is still to answer: nothing waits on
            // it meanwhile.
            let reload = std::thread::spawn(|| reloaded(&kept_off_the_tailnet()));
            let deadline = Instant::now() + WITHIN;
            while !reload.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            let waited = !reload.is_finished();
            go.send(()).unwrap();
            reload.join().unwrap();
            assert!(!waited, "the reload waited for the node");

            let creds = admitting.join().unwrap().unwrap();
            assert_eq!(creds.address, "127.0.0.1");
            assert!(listening_in_tailnet().is_empty());
            // The port it opened meanwhile is let go of.
            let mut end = node.listener_end.lock().unwrap().take().unwrap();
            end.set_read_timeout(Some(WITHIN)).unwrap();
            assert_eq!(end.read(&mut [0u8; 64]).unwrap(), 0);
        }

        #[test]
        fn a_client_on_loopback_is_this_machines_own_without_a_node() {
            let _turn = TEST_TURN.lock().unwrap_or_else(PoisonError::into_inner);
            assert_eq!(
                way_in(
                    "127.0.0.1".parse().unwrap(),
                    &handed_from().to_string(),
                    true
                ),
                Way::System("127.0.0.1".parse().unwrap())
            );
            wezterm_ssh::set_tailnet_arrivals(Some(Arc::new(StandIn::default())));
            let _unregister = Unregister;
            let tailnet = Way::Tailnet(server_ip());
            assert_eq!(
                way_in(
                    "127.0.0.1".parse().unwrap(),
                    &handed_from().to_string(),
                    true
                ),
                tailnet
            );
            // Unless this host keeps QUIC off its tailnet, as it does by
            // default: its node opens no port for it.
            assert_eq!(
                way_in(
                    "127.0.0.1".parse().unwrap(),
                    &handed_from().to_string(),
                    false
                ),
                Way::System("127.0.0.1".parse().unwrap())
            );
            // As an IPv6 socket names an IPv4 client.
            assert_eq!(
                way_in(
                    "127.0.0.1".parse().unwrap(),
                    "[::ffff:127.0.0.1]:40000",
                    true
                ),
                tailnet
            );
            // Not loopback, not known, or not said: as it arrived.
            let lan: IpAddr = "192.0.2.7".parse().unwrap();
            assert_eq!(
                way_in(lan, &handed_from().to_string(), true),
                Way::System(lan)
            );
            assert_eq!(
                way_in("127.0.0.1".parse().unwrap(), "127.0.0.1:40001", true),
                Way::System("127.0.0.1".parse().unwrap())
            );
            assert_eq!(
                way_in("127.0.0.1".parse().unwrap(), "", true),
                Way::System("127.0.0.1".parse().unwrap())
            );
        }
    }
}
