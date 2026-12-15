//! A tunnel, in user space: ThinkTerm's own TCP/IP stack
//! (`ts_netstack_smoltcp`) on the tunnel's addresses, its packets carried
//! by WireGuard (`ts_tunnel`) over a UDP socket of its own to the servers
//! the configuration names. Nothing on the machine routes through it; a
//! connection is asked of it by address ([`Tunnel::connect`]).
//!
//! `ts_tunnel` is the WireGuard of the Tailscale library: the handshake,
//! the sessions and their timers. What it leaves to its caller is here:
//! which server carries an address (`AllowedIPs`, the narrowest range
//! first), that what a server sends comes from its own range, the 16-byte
//! padding, the servers' addresses on the underlay, the persistent
//! keepalive, and a new handshake when a server stops answering -- which
//! `ts_tunnel` can start by itself too, but which this does with more:
//! the session forgotten, the server's other addresses tried, its name
//! looked up again (see [`NO_ANSWER`]); `ts_tunnel`'s is turned off.

use crate::config::{own_addresses, split_endpoint, TunnelConfig};
use crate::report::{unix_now, PeerReport};
use anyhow::{anyhow, Context, Result};
use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, Notify};
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};
use ts_netstack_smoltcp as netstack;
use ts_netstack_smoltcp::CreateSocket;
use ts_packet::PacketMut;
use ts_tunnel::{Endpoint, NodeKeyPair, PeerConfig as WgPeer, PeerId};

pub use netstack::netsock::TcpStream;

/// After data went to a server with nothing back for this long, the
/// session is taken to be gone -- the server restarted, or the path
/// changed -- and a new handshake starts: the kernel's 15 s
/// (KEEPALIVE_TIMEOUT plus REKEY_TIMEOUT). Not sooner: a server that is
/// there but has nothing to send back -- what it was sent went to a host
/// that does not answer -- says so with a keepalive only after 10 s, and
/// the session its other connections run on is not to be thrown away
/// before that.
const NO_ANSWER: Duration = Duration::from_secs(15);

/// How often the timers of this file are looked at: keepalives, servers
/// that stopped answering, addresses to resolve again.
const TICK: Duration = Duration::from_secs(1);

/// How long a server's name is trusted while it does not answer, before it
/// is resolved again: a dynamic DNS name may have moved.
const RESOLVE_AGAIN: Duration = Duration::from_secs(60);

/// A WireGuard message's type, its first byte: a server's handshake, and
/// its response to the tunnel's.
const HANDSHAKE_INITIATION: u8 = 1;
const HANDSHAKE_RESPONSE: u8 = 2;
const TRANSPORT_DATA: u8 = 4;

/// The sender index in a handshake response is the receiver index in the
/// transport packet confirming that session. Both occupy bytes 4 through 7.
fn message_index(datagram: &[u8]) -> Option<[u8; 4]> {
    datagram.get(4..8)?.try_into().ok()
}

/// The largest packet the underlay takes: a UDP datagram.
const DATAGRAM_MAX: usize = 65535;

/// A tunnel that runs until it is stopped or dropped.
pub struct Tunnel {
    channel: netstack::netcore::Channel,
    v4: Option<Ipv4Addr>,
    v6: Option<Ipv6Addr>,
    config: TunnelConfig,
    shared: Arc<Mutex<Vec<PeerReport>>>,
    stop: CancellationToken,
    probe: Arc<Notify>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Tunnel {
    /// Starts the tunnel on the current Tokio runtime: binds its UDP
    /// sockets, resolves its servers and sends each a handshake. `name` is
    /// what its log lines call it.
    pub async fn start(name: &str, config: TunnelConfig) -> Result<Tunnel> {
        let (v4, v6) = own_addresses(&config);
        let udp4 = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
            .await
            .context("opening the tunnel's UDP socket")?;
        // A machine without IPv6 reaches its servers over IPv4 alone.
        let udp6 = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)).await.ok();

        let (mut stack, pipe) = netstack::piped(netstack::netcore::Config {
            mtu: usize::from(config.mtu()),
            tcp_buffer_size: 256 * 1024,
            command_channel_capacity: Some(128),
            ..Default::default()
        });
        let channel = netstack::HasChannel::command_channel(&stack);

        let shared = Arc::new(Mutex::new(
            config
                .peers
                .iter()
                .map(|peer| PeerReport {
                    public_key: peer.public_key.to_string(),
                    endpoint: peer.endpoint.clone(),
                    ..PeerReport::default()
                })
                .collect(),
        ));
        let stop = CancellationToken::new();
        let mut tasks = vec![tokio::spawn(async move { stack.run_tokio().await })];
        // Answered by the stack, which only runs from here on.
        // connect binds the first address of each family. The interface
        // has two slots even if the imported file lists additional addresses.
        let ips: Vec<IpAddr> = v4
            .map(IpAddr::V4)
            .into_iter()
            .chain(v6.map(IpAddr::V6))
            .collect();
        if let Err(err) = netstack::netcore::NetstackControl::set_ips(&channel, ips).await {
            for task in &tasks {
                task.abort();
            }
            anyhow::bail!("giving the tunnel its addresses: {err}");
        }
        let mut wire = Wire::new(name, &config, udp4, udp6, pipe, Arc::clone(&shared));
        let stopping = stop.clone();
        let probe = Arc::new(Notify::new());
        let requested = Arc::clone(&probe);
        tasks.push(tokio::spawn(
            async move { wire.run(stopping, requested).await },
        ));
        Ok(Tunnel {
            channel,
            v4,
            v6,
            config,
            shared,
            stop,
            probe,
            tasks,
        })
    }

    /// A TCP connection to `remote` through the tunnel, within `timeout`.
    /// Fails at once for an address no server of the tunnel carries.
    pub async fn connect(&self, remote: SocketAddr, timeout: Duration) -> Result<TcpStream> {
        if self.config.peer_for(remote.ip()).is_none() {
            anyhow::bail!(
                "{} is outside the tunnel: no AllowedIPs of its servers holds it",
                remote.ip()
            );
        }
        let local: IpAddr = match remote {
            SocketAddr::V4(_) => self
                .v4
                .context("the tunnel has no IPv4 address of its own (Address)")?
                .into(),
            SocketAddr::V6(_) => self
                .v6
                .context("the tunnel has no IPv6 address of its own (Address)")?
                .into(),
        };
        let local = SocketAddr::new(local, ephemeral_port());
        match tokio::time::timeout(timeout, self.channel.tcp_connect(local, remote)).await {
            Ok(Ok(stream)) => Ok(stream),
            Ok(Err(err)) => Err(anyhow!("{err}")),
            Err(_) => Err(anyhow!("no answer within {}s", timeout.as_secs())),
        }
    }

    /// Stops the tunnel, though something may still hold it: its socket
    /// closes, and the connections through it end (see [`Tunnel::stopped`]).
    pub fn stop(&self) {
        self.stop.cancel();
        for task in &self.tasks {
            task.abort();
        }
    }

    /// Done once the tunnel is stopped: what a connection through it ends
    /// on, as the stack it ran on has gone.
    pub fn stopped(&self) -> WaitForCancellationFutureOwned {
        self.stop.clone().cancelled_owned()
    }

    /// Has every server asked anew, with a new handshake: `up` on a
    /// tunnel already on. Until one answers it is not ready: a session from
    /// before says nothing about whether the server is there now.
    pub(crate) fn request_probe(&self) {
        for peer in self.shared.lock().unwrap().iter_mut() {
            peer.ready = false;
        }
        self.probe.notify_one();
    }

    /// How each server of the tunnel is doing.
    pub fn peers(&self) -> Vec<PeerReport> {
        self.shared.lock().unwrap().clone()
    }

    /// The configuration the tunnel runs on.
    pub fn config(&self) -> &TunnelConfig {
        &self.config
    }
}

/// A local port for a connection, from the dynamic range: the next one
/// after a start picked at random, so that connections made at once -- a
/// login's sessions reconnecting -- never draw the same one.
fn ephemeral_port() -> u16 {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::OnceLock;
    const FIRST: u32 = 49152;
    const COUNT: u32 = 65535 - FIRST + 1;
    static START: OnceLock<u32> = OnceLock::new();
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let start = *START.get_or_init(|| {
        let mut bytes = [0u8; 4];
        let _ = getrandom::fill(&mut bytes);
        u32::from_le_bytes(bytes)
    });
    let n = start.wrapping_add(NEXT.fetch_add(1, Ordering::Relaxed));
    (FIRST + n % COUNT) as u16
}

/// What a packet of `len` bytes is padded to: the next multiple of 16, but
/// not past the MTU (as the kernel's WireGuard pads).
fn padded_len(len: usize, mtu: u16) -> usize {
    (len.div_ceil(16) * 16).min(usize::from(mtu).max(len))
}

/// A server, as the wire sees it.
struct Peer {
    id: PeerId,
    config: crate::config::PeerConfig,
    /// The active endpoint is first. Keep the alternatives for retries.
    addresses: VecDeque<SocketAddr>,
    last_initiation: Option<SocketAddr>,
    /// An early TCP packet can start a handshake while DNS is pending.
    pending_initiation: Option<PacketMut>,
    /// The local receiver index awaiting responder key confirmation.
    confirming: Option<ResponderHandshake>,
    /// When its Endpoint was last resolved, or tried.
    resolved_at: Option<Instant>,
    resolving: bool,
    /// When the tunnel last sent it anything, and last heard from it.
    last_tx: Option<Instant>,
    last_rx: Option<Instant>,
    /// Data sent since it last answered: since when.
    unanswered: Option<Instant>,
    /// A handshake it has not answered yet: since when it was asked.
    initiated: Option<Instant>,
}

struct ResponderHandshake {
    index: [u8; 4],
    received: u64,
}

/// The tunnel's packets, both ways: what runs its WireGuard.
struct Wire {
    /// The tunnel's name, for its log lines. They name a server by its
    /// place in the configuration, never by its address or its name: the
    /// log is no list of where the person's tunnels go.
    name: String,
    config: TunnelConfig,
    wg: Endpoint,
    peers: Vec<Peer>,
    udp4: UdpSocket,
    udp6: Option<UdpSocket>,
    pipe: netstack::WakingPipe,
    shared: Arc<Mutex<Vec<PeerReport>>>,
    resolved_tx: mpsc::UnboundedSender<(usize, Result<VecDeque<SocketAddr>, String>)>,
    resolved_rx: mpsc::UnboundedReceiver<(usize, Result<VecDeque<SocketAddr>, String>)>,
}

impl Wire {
    fn new(
        name: &str,
        config: &TunnelConfig,
        udp4: UdpSocket,
        udp6: Option<UdpSocket>,
        pipe: netstack::WakingPipe,
        shared: Arc<Mutex<Vec<PeerReport>>>,
    ) -> Self {
        let private =
            ts_keys::Export::<ts_tunnel::NodePrivateKey>::from_bytes(config.private_key.0).import();
        let mut wg = Endpoint::new(NodeKeyPair::from(private));
        // A server that stops answering is this file's to see to
        // (NO_ANSWER): with ts_tunnel's rule on too, each would start a
        // handshake, one cutting the other's short.
        wg.set_no_answer_handshake(false);
        let mut peers = vec![];
        for (index, peer) in config.peers.iter().enumerate() {
            let id = PeerId(index as u32);
            // Every key is the tunnel's once (config::parse), so this
            // never collides.
            wg.upsert_peer(wg_peer(id, peer));
            peers.push(Peer {
                id,
                config: peer.clone(),
                addresses: VecDeque::new(),
                last_initiation: None,
                pending_initiation: None,
                confirming: None,
                resolved_at: None,
                resolving: false,
                last_tx: None,
                last_rx: None,
                unanswered: None,
                initiated: None,
            });
        }
        let (resolved_tx, resolved_rx) = mpsc::unbounded_channel();
        Self {
            name: name.to_string(),
            config: config.clone(),
            wg,
            peers,
            udp4,
            udp6,
            pipe,
            shared,
            resolved_tx,
            resolved_rx,
        }
    }

    async fn run(&mut self, stop: CancellationToken, probe: Arc<Notify>) {
        for index in 0..self.peers.len() {
            self.resolve(index, Instant::now());
        }
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut buf4 = vec![0u8; DATAGRAM_MAX];
        let mut buf6 = vec![0u8; DATAGRAM_MAX];
        let stopped = stop.cancelled();
        tokio::pin!(stopped);
        loop {
            let next_event = self.wg.next_event().map(|range| range.end());
            tokio::select! {
                _ = &mut stopped => return,
                _ = probe.notified() => {
                    let now = Instant::now();
                    for index in 0..self.peers.len() {
                        if self.peers[index].addresses.is_empty()
                            || self.peers[index].resolved_at.is_none_or(|at| now.duration_since(at) >= RESOLVE_AGAIN)
                        {
                            self.resolve(index, now);
                        }
                        if !self.peers[index].addresses.is_empty() {
                            self.probe(index).await;
                        }
                    }
                }
                packet = self.pipe.rx.recv_async() => match packet {
                    Some(packet) => self.outbound(&packet).await,
                    // The stack has gone: so has the tunnel.
                    None => return,
                },
                got = self.udp4.recv_from(&mut buf4) => {
                    if let Ok((len, from)) = got {
                        self.inbound(&buf4[..len], from).await;
                    }
                }
                got = recv_maybe(self.udp6.as_ref(), &mut buf6) => {
                    if let Ok((len, from)) = got {
                        self.inbound(&buf6[..len], from).await;
                    }
                }
                Some((index, resolved)) = self.resolved_rx.recv() => self.resolved(index, resolved).await,
                _ = sleep_until(next_event) => {
                    let out = self.wg.dispatch_events(Instant::now());
                    self.transmit(out.to_peers, None).await;
                }
                _ = tick.tick() => self.tick().await,
            }
        }
    }

    async fn probe(&mut self, index: usize) {
        let now = Instant::now();
        let renewed = self.renew(index);
        let out = self.wg.send(now, [renewed]);
        self.transmit(out.to_peers, None).await;
    }

    /// Forgets the server's session, which its next packet then makes anew
    /// with a handshake: that packet, an empty one, to send. Its last
    /// handshake stays in the report, to be shown. What guards against a
    /// handshake of its replayed stays too (`Endpoint::restart_peer`):
    /// removed and added back, the server would be taken for new, and one
    /// of its initiations seen before answered again.
    fn renew(&mut self, index: usize) -> (PeerId, Vec<PacketMut>) {
        let peer = &mut self.peers[index];
        let id = peer.id;
        self.wg.restart_peer(id);
        peer.unanswered = None;
        peer.initiated = None;
        peer.confirming = None;
        peer.pending_initiation = None;
        self.shared.lock().unwrap()[index].ready = false;
        (id, vec![PacketMut::new(0)])
    }

    /// A packet from the tunnel's own stack, for the server that carries
    /// its destination; dropped when none does.
    async fn outbound(&mut self, packet: &[u8]) {
        let mut packet = PacketMut::from(packet);
        let Some(dst) = packet.get_dst_addr() else {
            return;
        };
        let Some(index) = self.config.peer_for(dst) else {
            return;
        };
        // WireGuard pads what it carries to 16 bytes, though never past
        // the MTU, which a full packet would then outgrow on the path; the
        // length in the IP header says where it ends.
        let len = packet.len();
        let padded = padded_len(len, self.config.mtu());
        if padded > len {
            packet.grow_back(padded - len);
        }
        let now = Instant::now();
        let peer = &mut self.peers[index];
        if peer.unanswered.is_none() {
            peer.unanswered = Some(now);
        }
        let out = self.wg.send(now, [(peer.id, vec![packet])]);
        self.transmit(out.to_peers, None).await;
    }

    /// A datagram from the underlay: WireGuard's to open, the packets in it
    /// handed to the stack if they come from the range of the server that
    /// sent them.
    async fn inbound(&mut self, datagram: &[u8], from: SocketAddr) {
        let now = Instant::now();
        let from = canonical(from);
        let out = self.wg.recv(now, [PacketMut::from(datagram)]);
        // recv processed a single datagram. A valid handshake produces a
        // reply for its peer. Authenticated transport (even an empty
        // keepalive) has that peer's entry in to_local.
        let kind = datagram.first().copied();
        let authenticated = match kind {
            Some(HANDSHAKE_INITIATION | HANDSHAKE_RESPONSE) => out.to_peers.keys().next(),
            Some(TRANSPORT_DATA) => out.to_local.keys().next(),
            _ => None,
        };
        if let Some(index) = authenticated.and_then(|id| self.index_of(*id)) {
            let peer = &mut self.peers[index];
            if kind == Some(HANDSHAKE_INITIATION) {
                // Credit a responder initiation only when the sender proves
                // possession of the new transport keys, including its PSK.
                peer.confirming = out.to_peers[&peer.id]
                    .iter()
                    .map(|packet| packet.as_ref())
                    .find(|bytes| bytes.first() == Some(&HANDSHAKE_RESPONSE))
                    .and_then(message_index)
                    .map(|index| ResponderHandshake {
                        index,
                        received: datagram.len() as u64,
                    });
            } else {
                let mut received = datagram.len() as u64;
                let confirmed = if kind == Some(HANDSHAKE_RESPONSE) {
                    peer.confirming = None;
                    true
                } else if let Some(pending) = peer
                    .confirming
                    .take_if(|pending| Some(pending.index) == message_index(datagram))
                {
                    received += pending.received;
                    true
                } else {
                    false
                };
                peer.last_rx = Some(now);
                peer.unanswered = None;
                if let Some(position) = peer.addresses.iter().position(|&addr| addr == from) {
                    peer.addresses.rotate_left(position);
                }
                let mut reports = self.shared.lock().unwrap();
                let report = &mut reports[index];
                report.rx_bytes += received;
                report.address = peer.addresses.front().map(ToString::to_string);
                if confirmed {
                    peer.last_initiation = None;
                    peer.initiated = None;
                    report.last_handshake = Some(unix_now());
                    report.ready = true;
                }
            }
        }
        for (id, packets) in out.to_local {
            let Some(index) = self.index_of(id) else {
                continue;
            };
            for mut packet in packets {
                let Some(len) = packet.get_ip_len() else {
                    continue;
                };
                if len > packet.len() {
                    continue;
                }
                packet.resize(len);
                // From the server's own range alone: WireGuard's
                // cryptokey routing.
                let allowed = packet
                    .get_src_addr()
                    .and_then(|src| self.config.peer_for(src))
                    == Some(index);
                if !allowed {
                    continue;
                }
                self.pipe.tx.send(packet.as_ref());
            }
        }
        self.transmit(out.to_peers, Some(from)).await;
    }

    /// Sends what WireGuard made for each server to where the server is.
    async fn transmit(
        &mut self,
        out: impl IntoIterator<Item = (PeerId, Vec<PacketMut>)>,
        reply_to: Option<SocketAddr>,
    ) {
        let now = Instant::now();
        for (id, packets) in out {
            let Some(index) = self.index_of(id) else {
                continue;
            };
            let peer = &mut self.peers[index];
            let mut sent = 0u64;
            for packet in packets {
                let kind = packet.as_ref().first().copied();
                let initiation = kind == Some(HANDSHAKE_INITIATION);
                let Some(&current) = peer.addresses.front() else {
                    if initiation {
                        peer.pending_initiation = Some(packet);
                    }
                    continue;
                };
                // A second initiation means the previous candidate didn't answer.
                let first = if kind == Some(HANDSHAKE_RESPONSE) {
                    // Answer the initiator at its configured candidate. Only confirmed
                    // transport promotes that address for subsequent traffic.
                    peer.addresses
                        .iter()
                        .position(|addr| Some(*addr) == reply_to)
                        .unwrap_or(0)
                } else {
                    usize::from(initiation && peer.last_initiation == Some(current))
                };
                for offset in 0..peer.addresses.len() {
                    let pos = (first + offset) % peer.addresses.len();
                    let addr = peer.addresses[pos];
                    let socket = if addr.is_ipv4() {
                        Some(&self.udp4)
                    } else {
                        self.udp6.as_ref()
                    };
                    if let Some(socket) = socket {
                        if socket.send_to(packet.as_ref(), addr).await.is_ok() {
                            sent += packet.len() as u64;
                            peer.last_tx = Some(now);
                            if kind != Some(HANDSHAKE_RESPONSE) {
                                peer.addresses.rotate_left(pos);
                            }
                            if initiation {
                                peer.last_initiation = Some(addr);
                                peer.initiated.get_or_insert(now);
                            }
                            break;
                        }
                    }
                }
            }
            if let Some(report) = self.shared.lock().unwrap().get_mut(index) {
                report.tx_bytes += sent;
                report.address = peer.addresses.front().map(ToString::to_string);
            }
        }
    }

    /// Keepalives, servers gone quiet, names to resolve again.
    async fn tick(&mut self) {
        let now = Instant::now();
        let mut out = vec![];
        for index in 0..self.peers.len() {
            let peer = &self.peers[index];
            if let Some(every) = peer.config.persistent_keepalive {
                let every = Duration::from_secs(u64::from(every));
                if !peer.addresses.is_empty() && peer.last_tx.is_none_or(|at| now - at >= every) {
                    // An empty packet is WireGuard's keepalive, and starts a
                    // handshake when there is no session.
                    out.push((peer.id, vec![PacketMut::new(0)]));
                }
            }
            if peer
                .unanswered
                .is_some_and(|since| now.duration_since(since) >= NO_ANSWER)
            {
                log::info!(
                    "wireguard: {}: server {} has not answered for {}s: a new handshake",
                    self.name,
                    index + 1,
                    NO_ANSWER.as_secs()
                );
                let renewed = self.renew(index);
                if !self.peers[index].addresses.is_empty() {
                    out.push(renewed);
                }
                let quiet_since = self.peers[index].last_rx;
                let stale = self.peers[index]
                    .resolved_at
                    .is_some_and(|at| now.duration_since(at) >= RESOLVE_AGAIN);
                if stale || quiet_since.is_none() {
                    self.resolve(index, now);
                }
            }
            // Keepalives and rekeys go on while a server is gone, though no
            // data waits for an answer: a handshake it leaves unanswered
            // says it is not there.
            if self.peers[index]
                .initiated
                .is_some_and(|since| now.duration_since(since) >= NO_ANSWER)
            {
                {
                    let mut shared = self.shared.lock().unwrap();
                    if std::mem::replace(&mut shared[index].ready, false) {
                        log::info!(
                            "wireguard: {}: server {} has not answered a handshake for {}s",
                            self.name,
                            index + 1,
                            NO_ANSWER.as_secs()
                        );
                    }
                }
                // A server whose name now leads elsewhere (a dynamic DNS
                // address that changed) is looked up again with nothing
                // waiting to go too: its keepalives and rekeys would go on
                // to the old address, unanswered, until a connection asked.
                if self.peers[index]
                    .resolved_at
                    .is_some_and(|at| now.duration_since(at) >= RESOLVE_AGAIN)
                {
                    self.resolve(index, now);
                }
            }
            if self.peers[index].addresses.is_empty()
                && self.peers[index]
                    .resolved_at
                    .is_none_or(|at| now.duration_since(at) >= TICK * 10)
            {
                self.resolve(index, now);
            }
        }
        for (id, packets) in out {
            let sent = self.wg.send(now, [(id, packets)]);
            self.transmit(sent.to_peers, None).await;
        }
    }

    /// Resolves a server's Endpoint on a thread of its own: the system's
    /// resolver blocks.
    fn resolve(&mut self, index: usize, now: Instant) {
        if std::mem::replace(&mut self.peers[index].resolving, true) {
            return;
        }
        self.peers[index].resolved_at = Some(now);
        let endpoint = self.peers[index].config.endpoint.clone();
        let have_v6 = self.udp6.is_some();
        let tx = self.resolved_tx.clone();
        tokio::task::spawn_blocking(move || {
            let _ = tx.send((index, resolve(&endpoint, have_v6)));
        });
    }

    async fn resolved(&mut self, index: usize, resolved: Result<VecDeque<SocketAddr>, String>) {
        let Some(peer) = self.peers.get_mut(index) else {
            return;
        };
        peer.resolving = false;
        let previous = peer.addresses.front().copied();
        {
            let mut shared = self.shared.lock().unwrap();
            let report = shared.get_mut(index);
            match resolved {
                Ok(mut addresses) => {
                    // DNS refresh must preserve progress through a stable set
                    // of answers, including the endpoint that last worked.
                    if let Some(pos) = addresses.iter().position(|addr| Some(*addr) == previous) {
                        addresses.rotate_left(pos);
                    }
                    peer.addresses = addresses;
                    if let Some(report) = report {
                        report.address = peer.addresses.front().map(ToString::to_string);
                        report.problem = None;
                    }
                }
                Err(err) => {
                    // Its name and why stay with the report, which the
                    // person reads; the log says which server only.
                    log::warn!(
                        "wireguard: {}: server {}'s Endpoint could not be looked up",
                        self.name,
                        index + 1
                    );
                    if let Some(report) = report {
                        report.problem = Some(err);
                    }
                }
            }
        }
        // The first handshake goes as soon as there is somewhere to send
        // it, rather than with the first connection. So does one to a
        // server found at another address while it is not answering: its
        // handshakes may have stopped by now (WireGuard gives up after 90
        // s), and nothing would go to the new address until a connection
        // asked. One that answers takes it with its next packet.
        let moved = previous.is_some() && peer.addresses.front().copied() != previous;
        let answering = self
            .shared
            .lock()
            .unwrap()
            .get(index)
            .is_some_and(|report| report.ready);
        if (previous.is_none() || (moved && !answering)) && !peer.addresses.is_empty() {
            let id = peer.id;
            let pending = peer.pending_initiation.take();
            let mut out = self
                .wg
                .send(Instant::now(), [(id, vec![PacketMut::new(0)])]);
            // A TCP SYN may already have started a handshake. Its initiation
            // was retained until the resolver gave us somewhere to send it.
            if let Some(packet) = pending {
                out.to_peers.entry(id).or_insert_with(|| vec![packet]);
            }
            self.transmit(out.to_peers, None).await;
        }
    }

    fn index_of(&self, id: PeerId) -> Option<usize> {
        let index = id.0 as usize;
        (index < self.peers.len()).then_some(index)
    }
}

fn wg_peer(id: PeerId, peer: &crate::config::PeerConfig) -> WgPeer {
    let key = ts_tunnel::NodePublicKey::from_bytes(peer.public_key.0);
    // All zeros is WireGuard's "no pre-shared key".
    let psk = peer.preshared_key.map_or([0u8; 32], |psk| psk.0);
    WgPeer::new(id, key, psk)
}

/// An IPv4 address reached through the IPv6 socket is the IPv4 address.
fn canonical(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(v4.into(), v6.port()),
            None => addr,
        },
        SocketAddr::V4(_) => addr,
    }
}

/// All usable endpoint addresses, in resolver order within each family.
fn resolve(endpoint: &str, have_v6: bool) -> Result<VecDeque<SocketAddr>, String> {
    let (host, port) = split_endpoint(endpoint).map_err(|err| format!("{err:#}"))?;
    let mut addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|err| format!("resolving {host}: {err}"))?
        .map(canonical)
        .filter(|addr| addr.is_ipv4() || have_v6)
        .collect();
    if addrs.is_empty() {
        return Err(format!("{host} has no address this machine can reach"));
    }
    addrs.sort_by_key(SocketAddr::is_ipv6);
    let mut seen = std::collections::HashSet::new();
    addrs.retain(|addr| seen.insert(*addr));
    Ok(addrs.into())
}

async fn recv_maybe(
    socket: Option<&UdpSocket>,
    buf: &mut [u8],
) -> std::io::Result<(usize, SocketAddr)> {
    match socket {
        Some(socket) => socket.recv_from(buf).await,
        None => std::future::pending().await,
    }
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at.into()).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{public_key_of, Key, PeerConfig};

    fn config_for(server: &Key) -> TunnelConfig {
        TunnelConfig {
            private_key: Key::generate(),
            addresses: ["10.0.0.2/32", "10.0.0.3/32", "fd00::2/128"]
                .iter()
                .map(|addr| addr.parse().unwrap())
                .collect(),
            mtu: None,
            peers: vec![PeerConfig {
                public_key: public_key_of(server),
                preshared_key: None,
                endpoint: "127.0.0.1:51820".into(),
                allowed_ips: vec!["10.0.0.0/24".parse().unwrap()],
                persistent_keepalive: None,
            }],
        }
    }

    async fn socket() -> UdpSocket {
        UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap()
    }

    async fn wire(config: &TunnelConfig) -> Wire {
        let (pipe, _) = netstack::WakingPipe::unbounded();
        let reports = vec![PeerReport::default(); config.peers.len()];
        Wire::new(
            "test",
            config,
            socket().await,
            None,
            pipe,
            Arc::new(Mutex::new(reports)),
        )
    }

    async fn receive(socket: &UdpSocket, kind: u8) -> PacketMut {
        let mut buf = [0u8; 2048];
        let len = tokio::time::timeout(Duration::from_secs(2), socket.recv(&mut buf))
            .await
            .expect("the expected WireGuard datagram")
            .unwrap();
        assert_eq!(buf[0], kind);
        PacketMut::from(&buf[..len])
    }

    #[tokio::test]
    async fn the_stack_binds_one_address_per_family() {
        let tunnel = Tunnel::start("test", config_for(&Key::generate()))
            .await
            .unwrap();
        assert_eq!(tunnel.v4, Some(Ipv4Addr::new(10, 0, 0, 2)));
        assert_eq!(tunnel.v6, Some("fd00::2".parse().unwrap()));
    }

    #[tokio::test]
    async fn handshake_waits_for_dns_and_retries_the_next_candidate() {
        let mut config = config_for(&Key::generate());
        config.peers[0].persistent_keepalive = Some(10);
        let mut wire = wire(&config).await;
        wire.peers[0].resolving = true;
        wire.tick().await;
        assert!(wire.wg.next_event().is_none());
        // Traffic can start a handshake while DNS is still outstanding.
        wire.probe(0).await;
        assert!(wire.peers[0].pending_initiation.is_some());
        let first = socket().await;
        let other = match UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).await {
            Ok(other) => {
                wire.udp6 = Some(UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)).await.unwrap());
                other
            }
            Err(_) => socket().await,
        };
        let candidates = VecDeque::from([first.local_addr().unwrap(), other.local_addr().unwrap()]);
        wire.resolved(0, Ok(candidates.clone())).await;
        receive(&first, HANDSHAKE_INITIATION).await;
        let retry = wire.wg.next_event().unwrap().end();
        let out = wire.wg.dispatch_events(retry);
        wire.transmit(out.to_peers, None).await;
        receive(&other, HANDSHAKE_INITIATION).await;
        wire.resolved(0, Ok(candidates)).await;
        assert_eq!(wire.peers[0].addresses[0], other.local_addr().unwrap());
        // After WireGuard gives up, an explicit up can start a fresh handshake.
        let out = wire.wg.dispatch_events(retry + Duration::from_secs(100));
        assert!(out.to_peers.is_empty());
        wire.probe(0).await;
        receive(&first, HANDSHAKE_INITIATION).await;
    }

    #[tokio::test]
    async fn responder_readiness_and_traffic_follow_the_confirmed_peer() {
        let server = Key::generate();
        let mut config = config_for(&server);
        let mut second = config.peers[0].clone();
        second.public_key = public_key_of(&Key::generate());
        config.peers.push(second);
        let mut wire = wire(&config).await;
        let remote = socket().await;
        let from = remote.local_addr().unwrap();
        let first = socket().await;
        for peer in &mut wire.peers {
            peer.addresses = VecDeque::from([first.local_addr().unwrap(), from]);
            peer.unanswered = Some(Instant::now());
        }
        let key = ts_keys::Export::<ts_tunnel::NodePrivateKey>::from_bytes(server.0).import();
        let mut endpoint = Endpoint::new(NodeKeyPair::from(key));
        let id = PeerId(0);
        endpoint.upsert_peer(WgPeer::new(
            id,
            ts_tunnel::NodePublicKey::from_bytes(config.public_key().0),
            [0; 32],
        ));
        let mut init = endpoint.send(Instant::now(), [(id, vec![PacketMut::new(0)])]);
        let init = init.to_peers.remove(&id).unwrap().pop().unwrap();
        wire.inbound(init.as_ref(), from).await;
        let response = receive(&remote, HANDSHAKE_RESPONSE).await;
        assert!(wire.peers[0].unanswered.is_some());
        assert!(!wire.shared.lock().unwrap()[0].answered());
        assert_eq!(wire.shared.lock().unwrap()[0].rx_bytes, 0);

        let mut ack = endpoint.recv(Instant::now(), [response]);
        let ack = ack.to_peers.remove(&id).unwrap().pop().unwrap();
        wire.inbound(ack.as_ref(), from).await;
        let established = wire.shared.lock().unwrap()[0].clone();
        assert!(established.answered());
        assert_eq!(established.rx_bytes, (init.len() + ack.len()) as u64);
        assert!(wire.peers[0].unanswered.is_none());
        assert_eq!(wire.peers[0].addresses[0], from);
        assert!(wire.peers[1].unanswered.is_some());
        assert_eq!(wire.shared.lock().unwrap()[1].rx_bytes, 0);

        let mut keepalive = endpoint.send(Instant::now(), [(id, vec![PacketMut::new(0)])]);
        let keepalive = keepalive.to_peers.remove(&id).unwrap().pop().unwrap();
        wire.peers[0].unanswered = Some(Instant::now());
        wire.inbound(keepalive.as_ref(), from).await;
        let received = established.rx_bytes + keepalive.len() as u64;
        assert_eq!(wire.shared.lock().unwrap()[0].rx_bytes, received);
        assert!(wire.peers[0].unanswered.is_none());
        assert!(wire.peers[1].unanswered.is_some());

        wire.peers[0].unanswered = Some(Instant::now() - NO_ANSWER);
        wire.inbound(keepalive.as_ref(), from).await;
        wire.inbound(&[], from).await;
        assert_eq!(wire.shared.lock().unwrap()[0].rx_bytes, received);
        wire.tick().await;
        let reports = wire.shared.lock().unwrap();
        assert!(!reports[0].answered());
        assert_eq!(reports[0].last_handshake, established.last_handshake);
    }

    #[tokio::test]
    async fn a_server_that_leaves_a_handshake_unanswered_is_not_up() {
        let mut wire = wire(&config_for(&Key::generate())).await;
        let server = socket().await;
        wire.peers[0].addresses = VecDeque::from([server.local_addr().unwrap()]);
        wire.shared.lock().unwrap()[0].ready = true;
        // A keepalive with no session asks for a handshake, as a rekey does.
        let id = wire.peers[0].id;
        let out = wire
            .wg
            .send(Instant::now(), [(id, vec![PacketMut::new(0)])]);
        wire.transmit(out.to_peers, None).await;
        receive(&server, HANDSHAKE_INITIATION).await;
        let asked = wire.peers[0].initiated.expect("a handshake asked for");
        wire.tick().await;
        assert!(
            wire.shared.lock().unwrap()[0].ready,
            "not given up on at once"
        );
        wire.peers[0].initiated = Some(asked - NO_ANSWER);
        // Looked up a while ago: its name may lead elsewhere by now.
        wire.peers[0].resolved_at = Some(asked - RESOLVE_AGAIN);
        wire.tick().await;
        assert!(!wire.shared.lock().unwrap()[0].ready);
        assert!(wire.peers[0].resolving, "its name is looked up again");

        // `up` asks anew, with a handshake of its own, whatever came before.
        wire.shared.lock().unwrap()[0].ready = true;
        wire.probe(0).await;
        assert!(!wire.shared.lock().unwrap()[0].ready);
        receive(&server, HANDSHAKE_INITIATION).await;
    }

    #[tokio::test]
    async fn a_server_found_at_a_new_address_is_asked_for_a_handshake_there() {
        let mut wire = wire(&config_for(&Key::generate())).await;
        let (old, new) = (socket().await, socket().await);
        wire.peers[0].addresses = VecDeque::from([old.local_addr().unwrap()]);
        // Not answering at the old address; its name now leads to the new one.
        wire.resolved(0, Ok(VecDeque::from([new.local_addr().unwrap()])))
            .await;
        receive(&new, HANDSHAKE_INITIATION).await;
    }

    #[test]
    fn packets_are_padded_to_sixteen_bytes_and_never_past_the_mtu() {
        assert_eq!(padded_len(60, 1280), 64);
        assert_eq!(padded_len(64, 1280), 64);
        assert_eq!(padded_len(1279, 1280), 1280);
        assert_eq!(padded_len(1420, 1420), 1420);
        assert_eq!(padded_len(1418, 1420), 1420);
        assert_eq!(padded_len(0, 1280), 0);
    }

    #[test]
    fn connections_made_at_once_get_ports_of_their_own() {
        let ports: std::collections::HashSet<u16> = (0..1000).map(|_| ephemeral_port()).collect();
        assert_eq!(ports.len(), 1000);
        assert!(ports.iter().all(|port| *port >= 49152));
    }
}
