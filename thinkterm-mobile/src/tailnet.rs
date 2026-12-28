//! The app's own node in a tailnet, so that a phone reaches the tailnet's
//! machines without the Tailscale app: the node the desktop's
//! `thinkterm-tailnet` holds for a whole machine
//! (`thinkterm_tailnet_engine::node`), held here by the app for itself.
//!
//! The shell says what the node runs on (`set`): its keys, which the shell
//! keeps where secrets go, a control server or Tailscale's own, an auth
//! key or a login in the browser. One thread starts and stops it and
//! starts it anew when it is given up, as the desktop's holder does;
//! connections to the tailnet's machines go through it (`dial`), and
//! everything else by the system's network as before. Where the library
//! does not run there is no node and nothing goes through one.
//!
//! A person can send the tailnet's machines by the system's network too
//! (`tailnet_use_system_network`), for the Tailscale app to carry them.
//! The node runs on then, for its machine list.
//!
//! QUIC to a machine reached through the node goes through it too, where
//! the person lets it (`quic`): its datagrams, to the one address the node
//! has for the machine, over a stream to the node (`datagrams`), as the
//! desktop's holder hands them to its client.

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

/// Where the node is and the machines it sees, for the shell to draw.
#[derive(uniffi::Record, Clone, Default, PartialEq)]
pub struct TailnetStatus {
    /// Grows with every change: the same number means nothing new.
    pub revision: u64,
    /// "off", "starting", "needs_login", "needs_approval" (logged in, and
    /// waiting to be let in: for an admin's approval, as a rule),
    /// "connected" or "failed".
    pub state: String,
    /// Where a person approves this device, while it needs a login.
    pub login_url: String,
    /// This device's name and address in the tailnet, once it is in.
    pub name: String,
    pub address: String,
    /// Why it is not in, when it failed -- or why what was asked of it
    /// (`tailnet_set`) could not be started on.
    pub error: String,
    pub peers: Vec<TailnetPeer>,
}

/// Another machine in the tailnet.
#[derive(uniffi::Record, Clone, Default, PartialEq)]
pub struct TailnetPeer {
    pub name: String,
    pub fqdn: String,
    /// Its addresses; empty for one it has not got.
    pub ipv4: String,
    pub ipv6: String,
    /// None while the control server has not said.
    pub online: Option<bool>,
    /// What it says it runs ("macOS", "iOS", "linux"...), its Linux
    /// distribution and a phone's model; empty where it does not say.
    pub os: String,
    pub distro: String,
    pub model: String,
}

/// What a node runs on. Blank fields mean none: Tailscale's own control
/// server, a name made from the keys, a login in the browser.
#[derive(uniffi::Record, Clone)]
pub struct TailnetConfig {
    /// The node's keys (`tailnet_new_keys`), kept by the shell.
    pub keys: String,
    pub control_url: String,
    pub hostname: String,
    pub auth_key: String,
}

/// How long a connection waits for the other machine.
const DIAL_TIMEOUT: Duration = Duration::from_secs(15);

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "ios", target_os = "android"))]
mod held {
    use super::{Datagrams, TailnetConfig, TailnetPeer, TailnetStatus, DIAL_TIMEOUT};
    use anyhow::{anyhow, bail, Context, Result};
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{mpsc, Arc, Mutex, OnceLock};
    use std::time::{Duration, Instant};
    use thinkterm_tailnet_engine::node::{self, Node, NodeConfig};
    use thinkterm_tailnet_engine::{datagrams, Family, Peer, Status};

    #[derive(Default)]
    struct State {
        /// What the shell last asked for; none for no node.
        wanted: Option<NodeConfig>,
        node: Option<Arc<Node>>,
        /// Nodes given up in a row since one last got in or as far as a
        /// login: each waits longer before it is given up in turn.
        given_up: u32,
        /// Why the settings asked for could not be started on.
        error: Option<String>,
        /// The node running is to make way for a new one on the same
        /// settings (`restart`).
        restart: bool,
    }

    static STATE: Mutex<State> = Mutex::new(State {
        wanted: None,
        node: None,
        given_up: 0,
        error: None,
        restart: false,
    });
    /// When the last restart for a failed connection was asked, in seconds
    /// of `clock`: at most one a minute.
    static LAST_RESCUE: AtomicU64 = AtomicU64::new(0);
    const RESCUE_EVERY_SECS: u64 = 60;
    /// When a connection through the node last brought anything in, in
    /// seconds of `clock`. An SSH session's keepalive is answered every
    /// half minute by default, so a node whose connections are alive is
    /// heard from well within this.
    static LAST_HEARD: AtomicU64 = AtomicU64::new(0);
    const HEARD_LATELY_SECS: u64 = 90;
    static REVISION: AtomicU64 = AtomicU64::new(1);

    /// The thread that starts and stops the node: neither is done on the
    /// shell's thread (a stop waits for the node to wind down) nor on the
    /// node's own.
    fn wake() -> &'static mpsc::Sender<()> {
        static WAKE: OnceLock<mpsc::Sender<()>> = OnceLock::new();
        WAKE.get_or_init(|| {
            let (tx, rx) = mpsc::channel();
            std::thread::Builder::new()
                .name("tailnet-holder".into())
                .spawn(move || {
                    while rx.recv().is_ok() {
                        // One look for however many changes came together.
                        while rx.try_recv().is_ok() {}
                        reconcile();
                    }
                })
                .expect("spawning the tailnet's holder");
            tx
        })
    }

    fn changed() {
        REVISION.fetch_add(1, Ordering::SeqCst);
        let _ = wake().send(());
    }

    /// Makes the node what was asked for: none, the one running, or a new
    /// one in place of one on other settings or given up.
    fn reconcile() {
        let (old, start) = {
            let mut state = STATE.lock().unwrap();
            let status = state.node.as_ref().map(|node| node.status());
            if matches!(status, Some(Status::Connected { .. } | Status::NeedsLogin { .. })) {
                state.given_up = 0;
            }
            let broken = state.node.as_ref().is_some_and(|node| node.is_broken());
            let stale = match (&state.node, &state.wanted) {
                (Some(node), Some(wanted)) => {
                    broken
                        || node.config().needs_restart_for(
                            wanted,
                            &status.clone().unwrap_or_default(),
                            node.was_in(),
                        )
                }
                (Some(_), None) => true,
                (None, _) => false,
            };
            if broken {
                state.given_up += 1;
            }
            // A node asked to make way goes as one on other settings does,
            // without counting against the next one's patience. The ask is
            // taken even when the node goes for another reason: left, it
            // would stop the node started in its place.
            let restart = std::mem::take(&mut state.restart);
            let stale = stale || (restart && state.node.is_some());
            let old = if stale { state.node.take() } else { None };
            // Counted as it is taken from here, before it stops: whoever
            // took it from here before finds it gone as what went through it
            // ends (`super::nodes_gone`).
            if old.is_some() {
                super::NODES_GONE.fetch_add(1, Ordering::SeqCst);
            }
            let start = match (&state.node, &state.wanted) {
                (None, Some(wanted)) => Some((wanted.clone(), state.given_up)),
                _ => None,
            };
            (old, start)
        };
        // One node on these keys at a time: the old one goes first.
        if let Some(old) = old {
            old.stop();
        }
        if let Some((config, given_up)) = start {
            let started = Node::start(config, node::broken_after(given_up), Box::new(changed));
            let mut state = STATE.lock().unwrap();
            match started {
                Ok(node) => {
                    state.node = Some(Arc::new(node));
                    state.error = None;
                }
                Err(err) => state.error = Some(format!("{err:#}")),
            }
        }
        REVISION.fetch_add(1, Ordering::SeqCst);
    }

    /// The node is this crate's to hold here.
    pub const SUPPORTED: bool = thinkterm_tailnet_engine::SUPPORTED;

    pub fn new_keys() -> Option<String> {
        node::new_node_keys().ok()
    }

    /// A new node in place of the one running, on the same settings: what
    /// the old one held -- its way to the control server and its relays,
    /// the paths to its peers -- belonged to a network the device may no
    /// longer be on, and a node's own watch for that does not run here
    /// (Android) or not while the app sleeps.
    pub fn restart() {
        STATE.lock().unwrap().restart = true;
        changed();
    }

    /// Seconds of the process's clock, counted from a while in: a time
    /// kept as 0 is long enough ago for each of its uses.
    fn clock() -> u64 {
        static CLOCK: OnceLock<std::time::Instant> = OnceLock::new();
        CLOCK.get_or_init(std::time::Instant::now).elapsed().as_secs() + RESCUE_EVERY_SECS.max(HEARD_LATELY_SECS)
    }

    /// A connection to a machine the node says is online did not get
    /// through: the node itself has likely gone stale, and is made anew --
    /// once a minute at most, so a machine that is merely slow to answer
    /// does not keep taking every other connection down with it. Not while
    /// another connection through the node is still heard from, as none
    /// through a stale one is: then it is that one machine that does not
    /// answer (on that port, past its firewall), and the rest are kept.
    fn rescue() {
        let now = clock();
        if now < LAST_HEARD.load(Ordering::SeqCst) + HEARD_LATELY_SECS {
            return;
        }
        let last = LAST_RESCUE.load(Ordering::SeqCst);
        if now < last + RESCUE_EVERY_SECS
            || LAST_RESCUE.compare_exchange(last, now, Ordering::SeqCst, Ordering::SeqCst).is_err()
        {
            return;
        }
        restart();
    }

    pub fn set(config: Option<TailnetConfig>) -> Result<()> {
        let blank = |text: String| Some(text.trim().to_string()).filter(|text| !text.is_empty());
        let wanted = match config {
            Some(config) => {
                let wanted = NodeConfig {
                    control_url: blank(config.control_url),
                    hostname: blank(config.hostname),
                    auth_key: blank(config.auth_key),
                    node_keys: config.keys,
                    // A phone takes nothing in: there is no sshd on it,
                    // nor a port anyone opened.
                    forward_ports: Vec::new(),
                    ports_opened_to: None,
                };
                // Found out before the node running is stopped for them.
                wanted.check().context("these settings")?;
                Some(wanted)
            }
            None => None,
        };
        let other = {
            let mut state = STATE.lock().unwrap();
            let other = state.wanted != wanted;
            state.wanted = wanted;
            state.error = None;
            other
        };
        // The machines reached through the node may be others now.
        if other {
            crate::quic::tailnet_changed();
        }
        changed();
        Ok(())
    }

    fn peer(peer: Peer) -> TailnetPeer {
        TailnetPeer {
            ipv4: peer.ipv4.map(|ip| ip.to_string()).unwrap_or_default(),
            ipv6: peer.ipv6.map(|ip| ip.to_string()).unwrap_or_default(),
            name: peer.name,
            fqdn: peer.fqdn,
            online: peer.online,
            os: peer.os,
            distro: peer.distro,
            model: peer.model,
        }
    }

    pub fn status() -> TailnetStatus {
        let (node, wanted, error) = {
            let state = STATE.lock().unwrap();
            (state.node.clone(), state.wanted.is_some(), state.error.clone())
        };
        let mut said = TailnetStatus {
            revision: REVISION.load(Ordering::SeqCst),
            state: "off".into(),
            ..Default::default()
        };
        let Some(node) = node else {
            if let Some(error) = error {
                said.state = "failed".into();
                said.error = error;
            } else if wanted {
                said.state = "starting".into();
            }
            return said;
        };
        match node.status() {
            // Given up, a new node about to take its place: still on its
            // way in, why it went for a quiet line.
            Status::Failed { error } if node.is_broken() => {
                said.state = "starting".into();
                said.error = error;
            }
            status if status.awaits_approval() => said.state = "needs_approval".into(),
            Status::Off | Status::HeldElsewhere => {}
            Status::Starting => {
                said.state = "starting".into();
                // What held up its last try to get in, while it tries again
                // by itself: for a quiet line under the state, no failure.
                said.error = node.shared().problem().unwrap_or_default();
            }
            Status::NeedsLogin { url } => {
                said.state = "needs_login".into();
                said.login_url = url;
            }
            Status::Connected { name, address } => {
                said.state = "connected".into();
                said.name = name;
                said.address = address.map(|ip| ip.to_string()).unwrap_or_default();
            }
            Status::Failed { error } => {
                said.state = "failed".into();
                said.error = error;
            }
        }
        said.peers = node.peers().into_iter().map(peer).collect();
        said
    }

    /// A connection to `host` through the node, when the node has a
    /// machine of that name or address; none for a host that is not the
    /// tailnet's -- or with no node -- which goes by the system's network.
    /// Beside it, how many nodes had gone when the one it goes through was
    /// taken (`super::nodes_gone`): with more gone, so has that one.
    pub async fn dial(host: &str, port: u16) -> Option<Result<(tokio::io::DuplexStream, u64)>> {
        // Every host is asked about here first, the tailnet's or not. An
        // address outside the tailnet's ranges is never one of its
        // machines: it goes by the system's network without a wait.
        if host
            .trim_end_matches('.')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| !in_tailnet_ranges(ip))
        {
            return None;
        }
        // A node asked for and not there yet -- about to start, or making
        // way for a new one (`restart`) -- is waited for as one getting in
        // is: a machine of the tailnet's dialled meanwhile would go by the
        // system's network and not be found. One that could not be
        // started is not waited for.
        let until = std::time::Instant::now() + node::starting_wait(DIAL_TIMEOUT);
        // A node on its way out -- stopped for a restart while this was
        // asked of it -- answers nothing, rather than that it knows no such
        // machine or cannot reach it: the node in its place is asked again,
        // as the desktop's proxy has it, not the system's network, and the
        // failure says nothing of the new node.
        let mut again = false;
        loop {
            let (node, gone) = loop {
                let (node, wanted, coming, gone) = {
                    let state = STATE.lock().unwrap();
                    let wanted = state.wanted.is_some();
                    (state.node.clone(), wanted, wanted && state.error.is_none(), super::nodes_gone())
                };
                match node {
                    Some(node) if !node.shared().is_going() => break (node, gone),
                    _ if coming && std::time::Instant::now() < until => {
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await
                    }
                    _ if again => return Some(Err(anyhow!("the tailnet's node stopped"))),
                    // The tailnet asked for and its node not there -- it could not start, or is
                    // still starting after the wait: a name only a tailnet resolves is not asked
                    // of the network's DNS server either (see below).
                    _ if wanted && node::is_tailnet_name(host, None) => {
                        return Some(Err(anyhow!(
                            "{host} is a name of the tailnet, whose node on this device is not \
                             running: it is not looked up anywhere else"
                        )))
                    }
                    _ => return None,
                }
            };
            // The machine list is waited for only while the node is getting
            // in, and only while it is new.
            let wait = getting_in(&node.status(), node.started())
                .min(until.saturating_duration_since(std::time::Instant::now()));
            let shared = node.shared();
            let asked = {
                let (shared, host) = (Arc::clone(&shared), host.to_string());
                tokio::task::spawn_blocking(move || shared.resolve(&host, Family::Any, wait, &|| false))
            };
            let ip = match asked.await {
                Ok(Some(ip)) => ip,
                // Asked again, once, of the node in its place.
                Ok(None) if shared.is_going() && !again => {
                    again = true;
                    continue;
                }
                // A name only a tailnet resolves, which the node in place
                // does not know -- not signed in yet, the machine not there:
                // not asked of the network's DNS server, which would learn
                // the tailnet's name and the machine's from it.
                Ok(None) if !shared.is_going() && shared.is_tailnet_name(host) => {
                    return Some(Err(anyhow!(
                        "{host} is a name of the tailnet, which this device's node does not know \
                         (yet): it is not looked up anywhere else"
                    )))
                }
                // A node in place that knows no such machine: not the
                // tailnet's, whichever node was asked first.
                Ok(None) if !shared.is_going() => return None,
                _ if again => return Some(Err(anyhow!("the tailnet's node stopped"))),
                _ => return None,
            };
            // Whether the machine dialled is one the node says is online, read
            // before the dial: a failure to reach it says the node is stale.
            let online = node.peers().iter().any(|peer| {
                peer.online == Some(true)
                    && (peer.ipv4.map(std::net::IpAddr::V4) == Some(ip) || peer.ipv6.map(std::net::IpAddr::V6) == Some(ip))
            });
            // The node's streams live on its runtime: the connection is made
            // and carried there, and this side holds the other end of a pipe.
            let (ours, theirs) = tokio::io::duplex(256 * 1024);
            let (answer, answered) = tokio::sync::oneshot::channel();
            let connecting = Arc::clone(&shared);
            node.spawn(async move {
                match connecting.tcp_connect(SocketAddr::new(ip, port), DIAL_TIMEOUT).await {
                    Ok(stream) => {
                        let _ = answer.send(Ok(()));
                        node::bridge(Heard(Box::pin(stream)), theirs).await;
                    }
                    Err(err) => {
                        let _ = answer.send(Err(err));
                    }
                }
            });
            match answered.await {
                Ok(Ok(())) => return Some(Ok((ours, gone))),
                _ if shared.is_going() && !again => again = true,
                Ok(Err(err)) => {
                    // Turned away by the machine itself, it was reached: the
                    // node is not what failed. Nor is a node on its way out.
                    if online && !shared.is_going() && !node::turned_away(&err) {
                        rescue();
                    }
                    return Some(Err(err));
                }
                Err(_) => return Some(Err(anyhow!("the tailnet's node stopped"))),
            }
        }
    }

    /// How much longer a node in `status`, `started` then, is waited for:
    /// only while it is getting in, and only while it is new. One that
    /// failed -- waiting for an administrator's approval -- or that is
    /// still getting in long after it started -- a control server it cannot
    /// reach -- may stay so for long, and a host that is not the tailnet's
    /// must not wait it out at every connection.
    fn getting_in(status: &Status, started: Instant) -> Duration {
        match status {
            Status::Starting => node::starting_wait(DIAL_TIMEOUT).saturating_sub(started.elapsed()),
            _ => Duration::ZERO,
        }
    }

    /// A connection through the node, noting when it brings anything in
    /// (`LAST_HEARD`).
    struct Heard<S>(std::pin::Pin<Box<S>>);

    impl<S: tokio::io::AsyncRead> tokio::io::AsyncRead for Heard<S> {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            let before = buf.filled().len();
            let read = self.0.as_mut().poll_read(cx, buf);
            if buf.filled().len() > before {
                LAST_HEARD.store(clock(), Ordering::SeqCst);
            }
            read
        }
    }

    impl<S: tokio::io::AsyncWrite> tokio::io::AsyncWrite for Heard<S> {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            self.0.as_mut().poll_write(cx, buf)
        }

        fn poll_flush(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            self.0.as_mut().poll_flush(cx)
        }

        fn poll_shutdown(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            self.0.as_mut().poll_shutdown(cx)
        }
    }

    /// Datagrams through the node to `to` and from there alone -- QUIC's,
    /// to the host's mux server -- once the node has `host` at that very
    /// address: none by the system's network, nor to another machine of
    /// the tailnet's. The desktop's holder answers its client so
    /// (`thinkterm-tailnet`'s `DatagramsTo`). A node not there yet or
    /// still getting in is waited for within `timeout`, as `dial` waits for
    /// it; and, as there, the node in place of one that went while it was
    /// asked -- stopped for a restart -- is asked again, once.
    pub async fn datagrams(host: &str, to: SocketAddr, timeout: Duration) -> Result<Datagrams> {
        anyhow::ensure!(in_tailnet_ranges(to.ip()), "the host's server is not at an address in the tailnet");
        let deadline = Instant::now() + timeout;
        let until = Instant::now() + node::starting_wait(timeout);
        let mut again = false;
        loop {
            let (node, nodes_gone) = loop {
                let (node, coming, gone) = {
                    let state = STATE.lock().unwrap();
                    let coming = state.wanted.is_some() && state.error.is_none();
                    (state.node.clone(), coming, super::nodes_gone())
                };
                match node {
                    Some(node) if !node.shared().is_going() => break (node, gone),
                    _ if coming && Instant::now() < until => {
                        tokio::time::sleep(Duration::from_millis(100)).await
                    }
                    _ if again => bail!("the tailnet's node stopped"),
                    _ => bail!("the tailnet's node is not running"),
                }
            };
            // As new for QUIC as for `dial`, whose time is longer: one that has
            // been getting in for longer than `timeout` may be about to be in.
            let wait = getting_in(&node.status(), node.started())
                .min(until.saturating_duration_since(Instant::now()));
            let shared = node.shared();
            // The machine `host` names, at its address of the family `to` is
            // of: `to` itself, or nothing goes.
            let family = if to.is_ipv4() { Family::V4 } else { Family::V6 };
            let resolved = {
                let (shared, host) = (Arc::clone(&shared), host.to_string());
                tokio::task::spawn_blocking(move || shared.resolve(&host, family, wait, &|| false))
                    .await
                    .context("asking the tailnet's node")?
            };
            if resolved != Some(to.ip()) {
                // A node on its way out answers nothing, rather than that it
                // has no such machine there.
                if shared.is_going() && !again {
                    again = true;
                    continue;
                }
                bail!("the tailnet's node does not have the host at the address its server gave");
            }
            let own = shared.own_address_like(to.ip()).with_context(|| {
                format!("this device has no IPv{} address in the tailnet", if to.is_ipv4() { 4 } else { 6 })
            })?;
            let (carrier, far) = stream_pair().context("a stream for the datagrams")?;
            // The node's sockets live on its runtime: bound and carried there.
            let (answer, answered) = tokio::sync::oneshot::channel();
            let binding = Arc::clone(&shared);
            node.spawn(async move {
                match binding.udp_bind(own, node::DYNAMIC_PORTS, Some(to)).await {
                    Ok(socket) => {
                        if answer.send(Ok(socket.local_addr())).is_ok() {
                            carry_through(socket, far, to).await;
                        }
                    }
                    Err(err) => {
                        let _ = answer.send(Err(err));
                    }
                }
            });
            match tokio::time::timeout_at(deadline.into(), answered).await {
                Ok(Ok(Ok(local))) => return Ok(Datagrams { carrier, local, nodes_gone }),
                // Turned down by a node on its way out, or dropped with it.
                Ok(Ok(Err(_)) | Err(_)) if shared.is_going() && !again => again = true,
                Ok(Ok(Err(err))) => return Err(err.context("a UDP port through the tailnet's node")),
                Ok(Err(_)) => bail!("the tailnet's node stopped"),
                Err(_) => return Err(std::io::Error::from(std::io::ErrorKind::TimedOut).into()),
            }
        }
    }

    /// Each end of a stream for datagrams gets this much buffer each way, as
    /// on the desktop (`thinkterm-tailnet`'s `SOCKET_BUFFER`): Darwin gives
    /// a socket pair 8 KiB, some six datagrams, past which those coming in
    /// wait in the node's socket, whose own room they soon fill.
    const DATAGRAMS_BUFFER: usize = 512 * 1024;

    /// A stream for datagrams between this side -- QUIC's relay, on QUIC's
    /// runtime -- and the node: this side's end, and the node's, to be
    /// carried on the node's runtime (`carry_through`), which wants it
    /// not to block.
    pub(super) fn stream_pair() -> std::io::Result<(thinkterm_quic::Carrier, std::os::unix::net::UnixStream)>
    {
        // The iOS app starts in Swift. Protect both writers when the node
        // or relay closes first. Socket::pair sets SO_NOSIGPIPE on Darwin.
        let (near, far) = socket2::Socket::pair(socket2::Domain::UNIX, socket2::Type::STREAM, None)?;
        // Best effort: with the system's own it works, only slower.
        for end in [&near, &far] {
            let _ = end.set_send_buffer_size(DATAGRAMS_BUFFER);
            let _ = end.set_recv_buffer_size(DATAGRAMS_BUFFER);
        }
        far.set_nonblocking(true)?;
        Ok((near.into(), far.into()))
    }

    /// Carries the datagrams of `socket`, a client's to `to` alone, over
    /// `far`, the node's end of a `stream_pair`, until either ends or the
    /// node goes: on the node's runtime.
    pub(super) async fn carry_through(
        socket: datagrams::UdpSocket,
        far: std::os::unix::net::UnixStream,
        to: SocketAddr,
    ) {
        match tokio::net::UnixStream::from_std(far) {
            Ok(far) => datagrams::carry(socket, Relayed(far), Some(to)).await,
            Err(err) => log::warn!("tailnet: the datagrams' stream: {err}"),
        }
    }

    /// The node's end of a stream for datagrams: what is written to it came
    /// in from the tailnet's machine, and is noted as heard from
    /// (`LAST_HEARD`), as what comes on a connection through the node is
    /// (`Heard`).
    struct Relayed<S>(S);

    impl<S: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for Relayed<S> {
        fn poll_read(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::pin::Pin::new(&mut self.0).poll_read(cx, buf)
        }
    }

    impl<S: tokio::io::AsyncWrite + Unpin> tokio::io::AsyncWrite for Relayed<S> {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            let wrote = std::pin::Pin::new(&mut self.0).poll_write(cx, buf);
            if matches!(wrote, std::task::Poll::Ready(Ok(n)) if n > 0) {
                LAST_HEARD.store(clock(), Ordering::SeqCst);
            }
            wrote
        }

        fn poll_flush(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::pin::Pin::new(&mut self.0).poll_flush(cx)
        }

        fn poll_shutdown(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::pin::Pin::new(&mut self.0).poll_shutdown(cx)
        }
    }

    /// Whether `host` would have gone through the node but for the switch
    /// (`super::SYSTEM_NETWORK`): the node is asked for, and `host` is one
    /// of the tailnet's machines as far as can be told without asking the
    /// network -- an address in its ranges, a name only a tailnet
    /// resolves, or a machine the node lists.
    pub fn diverted(host: &str) -> bool {
        let host = host.trim_end_matches('.');
        let (wanted, node) = {
            let state = STATE.lock().unwrap();
            (state.wanted.is_some(), state.node.clone())
        };
        if !wanted {
            return false;
        }
        if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            return in_tailnet_ranges(ip);
        }
        is_of_tailnet(node.as_deref(), host)
    }

    /// Whether the name `host` is one of the tailnet's, as far as can be
    /// told without asking the network: one only a tailnet resolves, or
    /// that of a machine `node` lists.
    fn is_of_tailnet(node: Option<&Node>, host: &str) -> bool {
        let Some(node) = node else {
            return node::is_tailnet_name(host, None);
        };
        node.shared().is_tailnet_name(host)
            || node.peers().iter().any(|peer| {
                peer.name.eq_ignore_ascii_case(host) || peer.fqdn.trim_end_matches('.').eq_ignore_ascii_case(host)
            })
    }

    /// A short name or custom domain may be missing until the replacement
    /// node has its peer list. Only a previously approved tailnet route
    /// may wait for it. `datagrams` still verifies the exact address.
    pub fn starting() -> bool {
        let state = STATE.lock().unwrap();
        state.wanted.is_some()
            && state.error.is_none()
            && (state.restart
                || state
                    .node
                    .as_ref()
                    .is_none_or(|node| node.shared().is_going() || matches!(node.status(), Status::Starting)))
    }

    /// Whether a connection to `host` would go through the node, as far as
    /// can be told without asking the network: as `dial` sends it. None
    /// while the node cannot say yet (`unsure`). A name of the tailnet's
    /// does (`is_of_tailnet`), and an address of a machine the node has
    /// (`says_of_address`): narrower than `diverted` for an address, as one
    /// in the tailnet's ranges that the node has no machine at -- another
    /// network's that uses them -- goes by the system's network with
    /// `dial`. All of it is read of one node at one moment: one made anew
    /// between two looks would pass for one that has no such machine.
    pub fn says(host: &str) -> Option<bool> {
        let host = host.trim_end_matches('.');
        let state = STATE.lock().unwrap();
        if state.wanted.is_none() {
            return Some(false);
        }
        let unsure = unsure(&state);
        match host.parse::<std::net::IpAddr>() {
            Ok(ip) => {
                let peers = state.node.as_ref().map(|node| node.peers()).unwrap_or_default();
                says_of_address(ip, unsure, &peers)
            }
            Err(_) if is_of_tailnet(state.node.as_deref(), host) => Some(true),
            Err(_) => (!unsure).then_some(false),
        }
    }

    /// Whether `ip` is a machine's the node has, out of `peers`, the
    /// machines it lists; none for an address in the tailnet's ranges while
    /// the node cannot say yet (`unsure`). One outside them never is.
    fn says_of_address(ip: std::net::IpAddr, unsure: bool, peers: &[Peer]) -> Option<bool> {
        let ip = ip.to_canonical();
        if !in_tailnet_ranges(ip) {
            return Some(false);
        }
        (!unsure).then(|| {
            peers.iter().any(|peer| {
                peer.ipv4.map(std::net::IpAddr::V4) == Some(ip)
                    || peer.ipv6.map(std::net::IpAddr::V6) == Some(ip)
            })
        })
    }

    /// Whether the node, asked for, cannot say yet which machines are the
    /// tailnet's, and is waited for as `dial` waits for it: none in place
    /// yet, or one made anew, or one getting in while it is new
    /// (`getting_in`). One still getting in after that says with what it
    /// has, as for `dial`.
    fn unsure(state: &State) -> bool {
        state.wanted.is_some()
            && state.error.is_none()
            && (state.restart
                || state.node.as_ref().is_none_or(|node| {
                    node.shared().is_going() || !getting_in(&node.status(), node.started()).is_zero()
                }))
    }

    /// Whether `ip` is in the ranges a tailnet gives its machines:
    /// 100.64.0.0/10 and fd7a:115c:a1e0::/48.
    pub(super) fn in_tailnet_ranges(ip: std::net::IpAddr) -> bool {
        // QUIC's system dialer converts IPv4-mapped IPv6 to IPv4.
        // Classify the address it will actually use.
        match ip.to_canonical() {
            std::net::IpAddr::V4(v4) => {
                let [a, b, ..] = v4.octets();
                a == 100 && (64..128).contains(&b)
            }
            std::net::IpAddr::V6(v6) => {
                let s = v6.segments();
                s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
            }
        }
    }

    #[cfg(test)]
    pub(super) mod tests {
        use super::{getting_in, in_tailnet_ranges, NodeConfig, Status, STATE};
        use crate::tailnet::{dial, system_failed, tailnet_use_system_network};
        use anyhow::anyhow;
        use std::time::Duration;

        #[test]
        fn either_end_of_the_relay_can_close_while_the_other_writes() {
            use std::io::{ErrorKind, Write};
            use std::os::unix::net::UnixStream;

            for node_closes in [true, false] {
                let (near, far) = super::stream_pair().unwrap();
                let near = UnixStream::from(near);
                assert!(socket2::SockRef::from(&far).nonblocking().unwrap());
                let (mut writer, reader) = if node_closes { (near, far) } else { (far, near) };
                drop(reader);
                // A program that another test is starting has a copy of the
                // closed end for a moment.
                let refused = (0..2000).find_map(|n| {
                    std::thread::sleep(Duration::from_millis(n.min(2)));
                    writer.write_all(b"x").err()
                });
                assert!(matches!(
                    refused.expect("it goes on being written to").kind(),
                    ErrorKind::BrokenPipe | ErrorKind::ConnectionReset
                ));
            }
        }

        #[test]
        fn both_datagram_stream_ends_get_the_buffer_space_the_kernel_grants() {
            // The default can already be at the limit. Measure what a
            // 512 KiB request gets on this kernel, separately each way.
            let (reference, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
            let reference = socket2::SockRef::from(&reference);
            let _ = reference.set_send_buffer_size(512 * 1024);
            let _ = reference.set_recv_buffer_size(512 * 1024);
            let (near, far) = super::stream_pair().unwrap();
            for (which, end) in
                [("near", socket2::SockRef::from(&near)), ("far", socket2::SockRef::from(&far))]
            {
                assert!(
                    end.send_buffer_size().unwrap() >= reference.send_buffer_size().unwrap(),
                    "{which}: sending"
                );
                assert!(
                    end.recv_buffer_size().unwrap() >= reference.recv_buffer_size().unwrap(),
                    "{which}: receiving"
                );
            }
        }

        /// A node is waited for while it gets in, and only while it is new:
        /// not one that is in, that waits for a person or that failed.
        #[test]
        fn only_a_new_node_getting_in_is_waited_for() {
            let now = std::time::Instant::now();
            let ago = |secs| now.checked_sub(Duration::from_secs(secs)).expect("up for longer");
            let new = getting_in(&Status::Starting, now);
            assert!(new > Duration::from_secs(14) && new <= Duration::from_secs(15), "{new:?}");
            let left = getting_in(&Status::Starting, ago(5));
            assert!(left > Duration::from_secs(9) && left <= Duration::from_secs(10), "{left:?}");
            assert_eq!(getting_in(&Status::Starting, ago(15)), Duration::ZERO);
            for status in [
                Status::Connected { name: "phone".into(), address: None },
                Status::NeedsLogin { url: "https://login.example/a".into() },
                Status::Failed { error: "no answer".into() },
            ] {
                assert_eq!(getting_in(&status, now), Duration::ZERO, "{status:?}");
            }
        }

        /// A real node, asked for by a control server that never answers, in
        /// place until dropped: it is getting in for as long.
        struct GettingIn {
            node: std::sync::Arc<super::Node>,
            _control: std::net::TcpListener,
            before: (Option<NodeConfig>, Option<std::sync::Arc<super::Node>>, Option<String>),
        }

        impl GettingIn {
            fn new() -> Self {
                let control = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                let config = NodeConfig {
                    control_url: Some(format!("http://{}", control.local_addr().unwrap())),
                    hostname: None,
                    auth_key: None,
                    node_keys: super::new_keys().unwrap(),
                    forward_ports: Vec::new(),
                    ports_opened_to: None,
                };
                let minute = Duration::from_secs(60);
                let node = super::Node::start(config.clone(), minute, Box::new(|| {})).unwrap();
                let node = std::sync::Arc::new(node);
                let mut state = STATE.lock().unwrap();
                let before =
                    (state.wanted.replace(config), state.node.replace(node.clone()), state.error.take());
                Self { node, _control: control, before }
            }
        }

        impl Drop for GettingIn {
            fn drop(&mut self) {
                let mut state = STATE.lock().unwrap();
                state.wanted = self.before.0.take();
                let in_place = std::mem::replace(&mut state.node, self.before.1.take());
                state.error = self.before.2.take();
                drop(state);
                // Not on the test's own runtime's thread.
                let nodes = [Some(self.node.clone()), in_place];
                std::thread::spawn(move || nodes.iter().flatten().for_each(|node| node.stop()))
                    .join()
                    .unwrap();
            }
        }

        /// A node made anew is counted as gone by the time it has stopped,
        /// once, and the node in its place is another: what failed with the
        /// old one is told from what fails through the new one.
        #[test]
        fn a_node_made_anew_is_counted_as_gone() {
            let _one = crate::quic::one_at_a_time();
            let getting_in = GettingIn::new();
            let before = crate::tailnet::nodes_gone();
            let (stopped, counted) = std::sync::mpsc::channel();
            getting_in.node.at_stop(move || {
                let _ = stopped.send(crate::tailnet::nodes_gone());
            });
            super::restart();
            assert_eq!(counted.recv_timeout(Duration::from_secs(20)), Ok(before + 1));
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            let made_anew = loop {
                assert!(std::time::Instant::now() < deadline, "no node in its place");
                if let Some(node) = STATE.lock().unwrap().node.clone() {
                    break node;
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            assert!(!std::sync::Arc::ptr_eq(&made_anew, &getting_in.node));
            assert_eq!(crate::tailnet::nodes_gone(), before + 1);
        }

        /// QUIC waits for a node getting in for all the time it has, however
        /// long ago the node started while that is new to `dial`: a reconnect
        /// has three seconds, and a node may take longer than that to get in.
        #[tokio::test]
        async fn quic_waits_for_a_node_that_has_been_getting_in_longer_than_it_has() {
            let _one = crate::quic::one_at_a_time();
            let getting_in = GettingIn::new();
            let has = Duration::from_millis(500);
            tokio::time::sleep(has + Duration::from_millis(200)).await;
            assert_eq!(getting_in.node.status(), Status::Starting);
            let asked = std::time::Instant::now();
            let tailnet = "100.100.1.2:60001".parse().unwrap();
            assert!(crate::tailnet::datagrams("box", tailnet, has).await.is_err(), "it never got in");
            let waited = asked.elapsed();
            assert!(waited >= has, "given up on after {waited:?}");
            // Nor can such a node say yet what is the tailnet's.
            assert_eq!(super::says("box"), None);
            assert_eq!(super::says("100.100.1.2"), None);
            assert_eq!(super::says("192.0.2.7"), Some(false));
        }

        #[test]
        fn only_a_tailnet_s_addresses_are_its_machines() {
            for ip in ["100.64.0.1", "100.127.255.254", "fd7a:115c:a1e0::5"] {
                assert!(in_tailnet_ranges(ip.parse().unwrap()), "{ip}");
            }
            for ip in ["100.63.255.255", "100.128.0.1", "192.0.2.10", "2001:db8::1", "fd7a:115c:a1e1::5"] {
                assert!(!in_tailnet_ranges(ip.parse().unwrap()), "{ip}");
            }
        }

        #[tokio::test]
        async fn the_switch_sends_the_tailnet_s_machines_by_the_system_s_network() {
            // The switch clears what QUIC keeps, which its tests use.
            let _one = crate::quic::one_at_a_time();
            // A node asked for that could not start, put in place by hand
            // so that no node starts: the tailnet's names then fail here,
            // and are looked up nowhere else.
            let before = {
                let mut state = STATE.lock().unwrap();
                let wanted = NodeConfig {
                    control_url: None,
                    hostname: None,
                    auth_key: None,
                    node_keys: String::new(),
                    forward_ports: Vec::new(),
                    ports_opened_to: None,
                };
                (state.wanted.replace(wanted), state.error.replace("could not start".into()))
            };
            let name = "box.example.ts.net";
            let said = |err: anyhow::Error| format!("{err:#}");

            assert!(matches!(dial(name, 22).await, Some(Err(_))));
            assert_eq!(said(system_failed(name, anyhow!("connecting timed out"))), "connecting timed out");

            tailnet_use_system_network(true);
            assert!(dial(name, 22).await.is_none());
            assert!(dial("100.100.1.2", 22).await.is_none());
            for host in [name, "100.100.1.2", "fd7a:115c:a1e0::9"] {
                assert_eq!(
                    said(system_failed(host, anyhow!("connecting timed out"))),
                    "reaching the tailnet's machine through the Tailscale app: connecting timed out",
                    "{host}"
                );
            }
            // A host that is not the tailnet's failed as it would have anyway.
            for host in ["192.0.2.10", "host.example.com"] {
                let failed = system_failed(host, anyhow!("connecting timed out"));
                assert_eq!(said(failed), "connecting timed out", "{host}");
            }
            // With no node asked for, every host went by the system's network
            // without the switch, so it is not what sent this one there.
            let wanted = STATE.lock().unwrap().wanted.take();
            assert_eq!(said(system_failed(name, anyhow!("connecting timed out"))), "connecting timed out");
            STATE.lock().unwrap().wanted = wanted;

            tailnet_use_system_network(false);
            assert!(matches!(dial(name, 22).await, Some(Err(_))));

            let mut state = STATE.lock().unwrap();
            (state.wanted, state.error) = before;
        }

        /// A node asked for that could not start, in place until dropped, so
        /// that no node starts: as `the_switch_sends_..._network` has it.
        pub(in crate::tailnet) struct WantedNotStarted(Option<NodeConfig>, Option<String>);

        impl WantedNotStarted {
            /// One that is to come yet, as while a node is made anew.
            pub(in crate::tailnet) fn coming_in() -> Self {
                let wanted = Self::new();
                STATE.lock().unwrap().error = None;
                wanted
            }

            fn new() -> Self {
                let mut state = STATE.lock().unwrap();
                let wanted = NodeConfig {
                    control_url: None,
                    hostname: None,
                    auth_key: None,
                    node_keys: String::new(),
                    forward_ports: Vec::new(),
                    ports_opened_to: None,
                };
                Self(state.wanted.replace(wanted), state.error.replace("could not start".into()))
            }
        }

        impl Drop for WantedNotStarted {
            fn drop(&mut self) {
                let mut state = STATE.lock().unwrap();
                (state.wanted, state.error) = (self.0.take(), self.1.take());
            }
        }

        #[test]
        fn a_restarting_node_can_still_redial_a_short_name() {
            let _one = crate::quic::one_at_a_time();
            let _wanted = WantedNotStarted::coming_in();
            for host in ["box", "box.private.corp"] {
                let params = crate::ssh::SshParams {
                    request_id: "test".into(),
                    host: host.into(),
                    port: 22,
                    other_addresses: Vec::new(),
                    user: "someone".into(),
                    auth: crate::ssh::Auth::Password(String::new()),
                    known_host: Some("SHA256:test".into()),
                    remote_command: String::new(),
                    keepalive_secs: 0,
                    jump: None,
                    quic: true,
                    quic_tailnet: true,
                };
                let target = crate::quic::target(&params).unwrap();
                let through = target.through_tailnet(host).unwrap();
                crate::quic::keep_a_ticket(
                    &through,
                    &[7; thinkterm_quic::PUBLIC_KEY_LEN],
                    &["100.100.1.2:60001".parse().unwrap()],
                );
                let dial =
                    crate::quic::redial(&target).expect("the replacement node will validate the address");
                assert_eq!(dial.target().path(), through.path());
                assert!(crate::quic::has_ticket(&through));
            }
        }

        /// QUIC's datagrams go through the node alone: with none running,
        /// or to an address that is not the tailnet's, or while the
        /// tailnet's machines go by the system's network, there are none --
        /// at once, with nothing sent anywhere.
        #[tokio::test]
        async fn without_a_node_to_go_through_quic_gets_no_datagrams() {
            let _one = crate::quic::one_at_a_time();
            let tailnet: std::net::SocketAddr = "100.100.1.2:60001".parse().unwrap();
            let said = |result: anyhow::Result<crate::tailnet::Datagrams>| {
                format!("{:#}", result.err().expect("no datagrams"))
            };
            let started = std::time::Instant::now();
            // No node asked for.
            let none =
                said(crate::tailnet::datagrams("box.example.ts.net", tailnet, Duration::from_secs(5)).await);
            assert_eq!(none, "the tailnet's node is not running");
            let _wanted = WantedNotStarted::new();
            let failed =
                said(crate::tailnet::datagrams("box.example.ts.net", tailnet, Duration::from_secs(5)).await);
            assert_eq!(failed, "the tailnet's node is not running");
            // Not an address of the tailnet's, whatever the node knows.
            let elsewhere = "192.0.2.7:60001".parse().unwrap();
            let outside = said(
                crate::tailnet::datagrams("box.example.ts.net", elsewhere, Duration::from_secs(5)).await,
            );
            assert_eq!(outside, "the host's server is not at an address in the tailnet");
            tailnet_use_system_network(true);
            let app =
                said(crate::tailnet::datagrams("box.example.ts.net", tailnet, Duration::from_secs(5)).await);
            tailnet_use_system_network(false);
            assert_eq!(app, "the tailnet's machines go by the system's network");
            assert!(started.elapsed() < Duration::from_secs(2), "none waited for");
        }

        /// What the node has -- its names, its machines' addresses, and
        /// every address in its ranges while it cannot say yet -- QUIC over
        /// the phone's own network neither looks up nor sends to, while the
        /// node is asked for and the Tailscale app does not carry the
        /// tailnet's machines: the network's DNS server hears no name of
        /// the tailnet's, and a host with addresses of both kinds is tried
        /// at the others alone. An address the node has no machine at goes
        /// by the phone's network, as SSH's connection does.
        #[test]
        fn quic_over_the_phone_s_network_leaves_the_tailnet_s_machines_to_the_node() {
            let _one = crate::quic::one_at_a_time();
            let params = crate::ssh::SshParams {
                request_id: "test".into(),
                host: "box.example".into(),
                port: 22,
                other_addresses: vec![
                    "box.tail0000.ts.net, 100.100.1.2".into(),
                    "192.0.2.7 fd7a:115c:a1e0::9".into(),
                ],
                user: "someone".into(),
                auth: crate::ssh::Auth::Password(String::new()),
                known_host: Some("SHA256:test".into()),
                remote_command: String::new(),
                keepalive_secs: 0,
                jump: None,
                quic: true,
                quic_tailnet: true,
            };
            let target = crate::quic::target(&params).unwrap();
            let all = ["box.example", "box.tail0000.ts.net", "100.100.1.2", "192.0.2.7", "fd7a:115c:a1e0::9"];
            // No node: every one goes by the phone's network, as before.
            assert_eq!(target.over_system_network().unwrap().hosts(), all);
            // Asked for and coming in: it cannot say yet which addresses in
            // its ranges are its machines', so none is sent to.
            let wanted = WantedNotStarted::coming_in();
            assert_eq!(target.over_system_network().unwrap().hosts(), ["box.example", "192.0.2.7"]);
            for (ip, by_system) in [
                ("192.0.2.7", true),
                ("::ffff:192.0.2.7", true),
                ("100.100.1.2", false),
                ("::ffff:100.100.1.2", false),
                ("fd7a:115c:a1e0::9", false),
            ] {
                let ip: std::net::IpAddr = ip.parse().unwrap();
                assert_eq!(crate::quic::by_system_network(&ip), by_system, "{ip}");
            }
            // What a reconnect would dial over the phone's network leaves the
            // tailnet's addresses out, and is not dialed with none left.
            let key = [7; thinkterm_quic::PUBLIC_KEY_LEN];
            let in_tailnet: std::net::SocketAddr = "100.100.1.2:60001".parse().unwrap();
            let elsewhere: std::net::SocketAddr = "192.0.2.7:60001".parse().unwrap();
            let mapped = "[::ffff:100.100.1.2]:60001".parse().unwrap();
            crate::quic::keep_a_ticket(&target, &key, &[in_tailnet, mapped, elsewhere]);
            assert_eq!(crate::quic::redial(&target).unwrap().addresses(), [elsewhere]);
            target.asked_again();
            crate::quic::keep_a_ticket(&target, &key, &[in_tailnet]);
            assert!(crate::quic::redial(&target).is_none());
            assert!(!crate::quic::has_ticket(&target));
            // A host with no other name than the tailnet's is not tried.
            let only = crate::ssh::SshParams {
                host: "box.tail0000.ts.net".into(),
                other_addresses: vec!["100.100.1.2".into()],
                ..params.clone()
            };
            assert!(crate::quic::target(&only).unwrap().over_system_network().is_none());
            // One that could not start has no machine at any address: those
            // in its ranges go by the phone's network -- another network's
            // that uses them -- as SSH's connection goes; a name only a
            // tailnet resolves still goes nowhere else.
            STATE.lock().unwrap().error = Some("could not start".into());
            let by_phone = ["box.example", "100.100.1.2", "192.0.2.7", "fd7a:115c:a1e0::9"];
            assert_eq!(target.over_system_network().unwrap().hosts(), by_phone);
            assert!(crate::quic::by_system_network(&"100.100.1.2".parse().unwrap()));
            assert_eq!(
                crate::quic::target(&only).unwrap().over_system_network().unwrap().hosts(),
                ["100.100.1.2"]
            );
            // The Tailscale app carries them: the phone's network it is.
            tailnet_use_system_network(true);
            assert_eq!(target.over_system_network().unwrap().hosts(), all);
            assert!(crate::quic::by_system_network(&"100.100.1.2".parse().unwrap()));
            tailnet_use_system_network(false);
            drop(wanted);
            assert_eq!(target.over_system_network().unwrap().hosts(), all);
        }

        /// An address in the tailnet's ranges is one of its machines where
        /// the node has a machine at it, written either way, once the node
        /// can say; one in the ranges that the node has no machine at is
        /// another network's. One outside them never is.
        #[test]
        fn an_address_is_the_tailnet_s_where_the_node_has_a_machine_at_it() {
            let peers = [super::Peer {
                ipv4: Some("100.100.1.2".parse().unwrap()),
                ipv6: Some("fd7a:115c:a1e0::9".parse().unwrap()),
                ..Default::default()
            }];
            let none: &[super::Peer] = &[];
            for (ip, unsure, peers, ours) in [
                ("100.100.1.2", false, &peers[..], Some(true)),
                ("::ffff:100.100.1.2", false, &peers[..], Some(true)),
                ("fd7a:115c:a1e0::9", false, &peers[..], Some(true)),
                ("100.100.1.3", false, &peers[..], Some(false)),
                ("fd7a:115c:a1e0::10", false, &peers[..], Some(false)),
                ("100.100.1.2", false, none, Some(false)),
                ("100.100.1.2", true, &peers[..], None),
                ("100.100.1.3", true, none, None),
                ("192.0.2.7", true, &peers[..], Some(false)),
                ("::ffff:192.0.2.7", true, &peers[..], Some(false)),
            ] {
                let ip: std::net::IpAddr = ip.parse().unwrap();
                assert_eq!(super::says_of_address(ip, unsure, peers), ours, "{ip}, unsure: {unsure}");
            }
        }

        /// QUIC over the phone's own network looks no name up while the
        /// node, asked for, is coming in -- it may be a short name of the
        /// tailnet's, which the node lists once in -- nor sends to an
        /// address in its ranges: both wait for the node, as SSH's
        /// connection does, and then go where it says. An address outside
        /// the ranges does not wait.
        #[tokio::test]
        async fn quic_over_the_phone_s_network_waits_for_a_node_coming_in() {
            use futures::FutureExt;
            let _one = crate::quic::one_at_a_time();
            let wanted = WantedNotStarted::coming_in();
            let outside =
                crate::quic::system_lookup("192.0.2.7", 60001, None).now_or_never().expect("not waited for");
            assert_eq!(outside.unwrap(), ["192.0.2.7:60001".parse::<std::net::SocketAddr>().unwrap()]);
            let name = crate::quic::system_lookup("box", 60001, Some("other"));
            // Not even where the sign-in reached the host by it: it is sent to
            // once the node says it has no machine there.
            let in_range = crate::quic::system_lookup("100.100.1.2", 60001, Some("100.100.1.2"));
            tokio::pin!(name, in_range);
            assert!(tokio::time::timeout(Duration::from_millis(300), name.as_mut()).await.is_err(), "waits");
            assert!(
                tokio::time::timeout(Duration::from_millis(300), in_range.as_mut()).await.is_err(),
                "waits"
            );

            // The node can say: it has `box` (its stand-in), and is no longer
            // coming in -- given up on, here, so that it has no machine at
            // the address. The name is the node's, and goes nowhere else; the
            // address, none of its machines', goes by the phone's network.
            let _node = crate::tailnet::stand_in::put_in_place("box", "100.100.1.9".parse().unwrap(), 22);
            STATE.lock().unwrap().error = Some("could not start".into());
            let name = tokio::time::timeout(Duration::from_secs(5), name).await.expect("waited no longer");
            assert_eq!(name.unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
            let in_range =
                tokio::time::timeout(Duration::from_secs(5), in_range).await.expect("waited no longer");
            assert_eq!(in_range.unwrap(), ["100.100.1.2:60001".parse::<std::net::SocketAddr>().unwrap()]);
            drop(wanted);
        }

        /// QUIC through the node end to end, as `datagrams` hands it out:
        /// two network stacks joined, the phone's node's and the host's;
        /// on the host's, a mux server listening through its node as the
        /// desktop's holder has one; and the phone's datagrams carried over
        /// the stream `stream_pair` makes, from the node's socket to the
        /// relay QUIC dials through. What comes in is heard from.
        #[tokio::test]
        async fn quic_goes_through_the_node_s_stack_to_the_server() {
            use super::{carry_through, clock, stream_pair, LAST_HEARD};
            use std::sync::atomic::Ordering;
            use std::sync::Arc;
            use ts_netstack_smoltcp::netcore::NetstackControl;
            use ts_netstack_smoltcp::{CreateSocket, HasChannel};
            let (a, b) = ts_netstack_smoltcp::piped_pair(Default::default());
            let (phone, host) = (a.command_channel(), b.command_channel());
            let (_a, _b) = (a.spawn_tokio(), b.spawn_tokio());
            let here: std::net::SocketAddr = "100.64.0.1:50000".parse().unwrap();
            let server: std::net::SocketAddr = "100.64.0.2:60001".parse().unwrap();
            phone.set_ips([here.ip()]).await.unwrap();
            host.set_ips([server.ip()]).await.unwrap();

            // The host's end: its mux server's datagrams through its node.
            let client = thinkterm_quic::Identity::generate().unwrap();
            let server_identity = thinkterm_quic::Identity::generate().unwrap();
            let admitted = Arc::new(thinkterm_quic::Admitted::new(Duration::from_secs(60 * 60)));
            admitted.admit(client.public_key()).unwrap();
            let (host_end, node_end) = stream_pair().unwrap();
            let server_socket = host.udp_bind(server).await.unwrap();
            let node_end = tokio::net::UnixStream::from_std(node_end).unwrap();
            tokio::spawn(thinkterm_tailnet_engine::datagrams::carry(server_socket, node_end, None));
            let relay = thinkterm_quic::Relay::start(host_end, server, None).unwrap();
            let config = thinkterm_quic::server_config(&server_identity, admitted).unwrap();
            let endpoint = thinkterm_quic::serve_through(relay, config).unwrap();
            thinkterm_quic::spawn(async move {
                let Some(incoming) = endpoint.accept().await else {
                    return;
                };
                let Ok(connection) = incoming.await else {
                    return;
                };
                if let Ok((mut send, mut recv)) = connection.accept_bi().await {
                    let mut buf = vec![0u8; 1024];
                    while let Ok(Some(n)) = recv.read(&mut buf).await {
                        if send.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                }
                connection.closed().await;
            })
            .detach();

            // The phone's end, as `datagrams` hands it to QUIC.
            LAST_HEARD.store(0, Ordering::SeqCst);
            let (near, far) = stream_pair().unwrap();
            let socket = phone.udp_bind(here).await.unwrap();
            tokio::spawn(carry_through(socket, far, server));
            let relay = thinkterm_quic::Relay::start(near, here, Some(server)).unwrap();
            let dialed = thinkterm_quic::dial_through(
                &client,
                server_identity.public_key(),
                relay,
                server,
                Duration::from_secs(10),
            )
            .await
            .expect("QUIC through the node");
            assert_eq!(dialed.remote_address(), server);
            let mut stream = dialed.open_stream().await.unwrap();
            futures::AsyncWriteExt::write_all(&mut stream, b"through the tailnet").await.unwrap();
            let mut echoed = vec![0u8; b"through the tailnet".len()];
            futures::AsyncReadExt::read_exact(&mut stream, &mut echoed).await.unwrap();
            assert_eq!(echoed, b"through the tailnet");
            assert!(LAST_HEARD.load(Ordering::SeqCst) + 5 >= clock(), "what came in was heard from");
            dialed.close();
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "ios", target_os = "android")))]
mod held {
    use super::{Datagrams, TailnetConfig, TailnetStatus};
    use anyhow::Result;

    /// No node here, wherever else the engine runs: on Windows the
    /// desktop's own holds it.
    pub const SUPPORTED: bool = false;

    pub fn new_keys() -> Option<String> {
        None
    }

    pub fn set(_config: Option<TailnetConfig>) -> Result<()> {
        anyhow::bail!("no tailnet on this system")
    }

    pub fn restart() {}

    pub fn status() -> TailnetStatus {
        TailnetStatus { state: "off".into(), ..Default::default() }
    }

    pub async fn dial(_host: &str, _port: u16) -> Option<Result<(tokio::io::DuplexStream, u64)>> {
        None
    }

    pub async fn datagrams(
        _host: &str,
        _to: std::net::SocketAddr,
        _timeout: std::time::Duration,
    ) -> Result<Datagrams> {
        anyhow::bail!("no tailnet on this system")
    }

    pub fn diverted(_host: &str) -> bool {
        false
    }

    pub fn starting() -> bool {
        false
    }

    pub fn says(_host: &str) -> Option<bool> {
        Some(false)
    }
}

/// The tailnet's machines go by the system's network, as every other
/// host does: the person's choice, for the Tailscale app to carry them
/// (`tailnet_use_system_network`). Off unless the shell says so.
static SYSTEM_NETWORK: AtomicBool = AtomicBool::new(false);

/// A connection to `host` through the app's own node, when it is one of
/// the tailnet's machines (`held::dial`), and how many nodes had gone when
/// the one it goes through was taken (`nodes_gone`); none for any other
/// host, nor for any while the tailnet's go by the system's network.
pub async fn dial(host: &str, port: u16) -> Option<anyhow::Result<(tokio::io::DuplexStream, u64)>> {
    if SYSTEM_NETWORK.load(Ordering::SeqCst) {
        return None;
    }
    #[cfg(all(test, unix))]
    if let Some(stand_in) = stand_in::claiming(host) {
        return Some(stand_in.dial().await);
    }
    held::dial(host, port).await
}

/// Whether `host` is one of the tailnet's machines that go through the
/// app's own node, as far as can be told without asking the network
/// (`held::says`); none while the node cannot say yet. None of them do
/// while the tailnet's machines go by the system's network.
pub(crate) fn node_says(host: &str) -> Option<bool> {
    if SYSTEM_NETWORK.load(Ordering::SeqCst) {
        return Some(false);
    }
    #[cfg(all(test, unix))]
    if stand_in::claiming(host).is_some() {
        return Some(true);
    }
    held::says(host)
}

/// Whether `host` is to be left to the app's own node now (`node_says`):
/// QUIC neither looks it up nor sends to it by the system's network, which
/// is to learn nothing of the tailnet. While the node cannot say yet, an
/// address it may have is; a name is not, and is waited for before it is
/// looked up (`settled`).
pub(crate) fn routes_through_node(host: &str) -> bool {
    node_says(host).unwrap_or_else(|| host.trim_end_matches('.').parse::<IpAddr>().is_ok())
}

/// `node_says`, once the node can say: at once for an address outside the
/// tailnet's ranges, or while the Tailscale app carries its machines;
/// otherwise not while the node is asked for and not in yet, as `dial`
/// waits for it -- a short name of the tailnet's is not known for one
/// before. The caller bounds the wait.
pub(crate) async fn settled(host: &str) -> bool {
    loop {
        if let Some(through) = node_says(host) {
            return through;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// How many of the app's nodes went -- stopped, or made anew -- since it
/// started.
static NODES_GONE: AtomicU64 = AtomicU64::new(0);

/// `NODES_GONE` now: what goes through the node in place now goes with it
/// once this has grown.
pub(crate) fn nodes_gone() -> u64 {
    NODES_GONE.load(Ordering::SeqCst)
}

/// A cached route may wait for a restart, never cross to another network.
pub(crate) fn can_redial_through_node(host: &str) -> bool {
    routes_through_node(host) || (!SYSTEM_NETWORK.load(Ordering::SeqCst) && held::starting())
}

/// Datagrams through the app's own node (`datagrams`).
pub(crate) struct Datagrams {
    /// This side's end of the stream they go over, framed
    /// (`thinkterm_quic::relay`).
    pub(crate) carrier: thinkterm_quic::Carrier,
    /// The address they leave from: this device's own in the tailnet.
    pub(crate) local: SocketAddr,
    /// How many nodes had gone when the one they go through was taken
    /// (`nodes_gone`).
    pub(crate) nodes_gone: u64,
}

/// Datagrams to `to` alone through the app's own node, for QUIC to the
/// machine the node has by `host` there (`held::datagrams`). None while the
/// tailnet's machines go by the system's network.
pub(crate) async fn datagrams(host: &str, to: SocketAddr, timeout: Duration) -> anyhow::Result<Datagrams> {
    anyhow::ensure!(
        !SYSTEM_NETWORK.load(Ordering::SeqCst),
        "the tailnet's machines go by the system's network"
    );
    #[cfg(all(test, unix))]
    if let Some(stand_in) = stand_in::claiming(host) {
        return stand_in.datagrams(to);
    }
    held::datagrams(host, to, timeout).await
}

/// What a connection to `host` by the system's network failed with, said
/// as having been for the Tailscale app to carry when the switch sent it
/// there: the shells look for these words to point at the app.
pub fn system_failed(host: &str, err: anyhow::Error) -> anyhow::Error {
    if SYSTEM_NETWORK.load(Ordering::SeqCst) && held::diverted(host) {
        return err.context("reaching the tailnet's machine through the Tailscale app");
    }
    err
}

/// Send the tailnet's machines by the system's network -- through the
/// Tailscale app, when it is on -- or, as by default, through the app's
/// own node. Either way the node runs on as it was asked to, and its
/// machine list with it. Connections made already stay as they are.
#[uniffi::export]
pub fn tailnet_use_system_network(on: bool) {
    // A machine reached one way before is reached the other way now: what
    // QUIC learnt of it the old way is no good for a reconnect, nor what a
    // dial under way learns (`quic::tailnet_changed`).
    if SYSTEM_NETWORK.swap(on, Ordering::SeqCst) != on {
        crate::quic::tailnet_changed();
    }
}

/// Whether this build can join a tailnet by itself: what the backend it
/// holds a node with says, not the engine alone.
#[uniffi::export]
pub fn tailnet_supported() -> bool {
    held::SUPPORTED
}

/// The keys of a new node, for the shell to keep where secrets go and
/// hand back with `tailnet_set`: they are the device's identity in the
/// tailnet, and new ones are a new device. None where there is no node.
#[uniffi::export]
pub fn tailnet_new_keys() -> Option<String> {
    held::new_keys()
}

/// Run a node on `config`, or none. Returns at once -- `tailnet_status`
/// says how it goes -- with why not when the settings are ones no node
/// can start on (an address that is none, keys that do not read), in
/// which case whatever ran before runs on.
#[uniffi::export]
pub fn tailnet_set(config: Option<TailnetConfig>) -> String {
    match held::set(config) {
        Ok(()) => String::new(),
        Err(err) => format!("{err:#}"),
    }
}

/// Where the node is and the machines it sees.
#[uniffi::export]
pub fn tailnet_status() -> TailnetStatus {
    held::status()
}

/// The device's network changed: the node running is made anew on the
/// same settings, its connections being the old network's. Nothing with
/// no node.
#[uniffi::export]
pub fn tailnet_restart() {
    held::restart()
}

/// A stand-in for the app's own node, for tests, as the desktop's tests
/// have one for its holder: it has one machine, by one name and at one
/// address in the tailnet, whose SSH it reaches on this machine's loopback
/// and whose datagrams it carries to and from a server on loopback, framed
/// as the node frames them. It is asked before the node, about that name
/// alone, while it is in place.
#[cfg(all(test, unix))]
pub(crate) mod stand_in {
    use std::io::{Read, Write};
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    pub(crate) struct StandIn {
        name: String,
        /// The machine's address in the tailnet.
        at: IpAddr,
        /// Where the machine's SSH listens, on loopback.
        ssh_port: u16,
        /// Connections made through it to the machine's SSH.
        pub(crate) dials: AtomicUsize,
        /// Datagrams it carried, either way.
        pub(crate) datagrams: AtomicUsize,
        /// Datagrams it was given for anywhere but where it was asked to
        /// send them.
        pub(crate) strays: AtomicUsize,
        /// Every UDP port turned down, as a node that cannot bind one.
        pub(crate) refuse: AtomicBool,
        /// Nothing goes through either way, as access rules that keep UDP
        /// out have it.
        pub(crate) cut: AtomicBool,
        /// Being made anew: a connection through it waits for the one in
        /// its place, as the node's do.
        pub(crate) coming: AtomicBool,
        /// What it handed out, to end at a restart.
        handed: Mutex<Vec<Handed>>,
    }

    enum Handed {
        Stream(UnixStream),
        Task(tokio::task::AbortHandle),
    }

    static STAND_IN: Mutex<Option<Arc<StandIn>>> = Mutex::new(None);

    /// The stand-in in place, when `host` is its machine's name.
    pub(crate) fn claiming(host: &str) -> Option<Arc<StandIn>> {
        let host = host.trim().trim_end_matches('.');
        STAND_IN.lock().unwrap().clone().filter(|stand_in| stand_in.name.eq_ignore_ascii_case(host))
    }

    /// The app's own node asked for and not in yet, as while it is made
    /// anew, until dropped: no node starts.
    pub(crate) fn coming_in() -> impl Sized {
        super::held::tests::WantedNotStarted::coming_in()
    }

    /// A stand-in in place until dropped.
    pub(crate) struct InPlace(Arc<StandIn>);

    impl std::ops::Deref for InPlace {
        type Target = StandIn;
        fn deref(&self) -> &StandIn {
            &self.0
        }
    }

    impl Drop for InPlace {
        fn drop(&mut self) {
            STAND_IN.lock().unwrap().take();
            self.0.restart();
        }
    }

    /// A stand-in whose machine is `name`, at `at` in the tailnet, its SSH
    /// on loopback at `ssh_port`; in place of the node for that name until
    /// it is dropped. One at a time, as what QUIC keeps is
    /// (`quic::one_at_a_time`).
    pub(crate) fn put_in_place(name: &str, at: IpAddr, ssh_port: u16) -> InPlace {
        let stand_in = Arc::new(StandIn {
            name: name.into(),
            at,
            ssh_port,
            dials: AtomicUsize::new(0),
            datagrams: AtomicUsize::new(0),
            strays: AtomicUsize::new(0),
            refuse: AtomicBool::new(false),
            cut: AtomicBool::new(false),
            coming: AtomicBool::new(false),
            handed: Mutex::new(Vec::new()),
        });
        let replaced = STAND_IN.lock().unwrap().replace(Arc::clone(&stand_in));
        assert!(replaced.is_none(), "one stand-in at a time");
        InPlace(stand_in)
    }

    impl StandIn {
        /// A connection to the machine's SSH through it, and how many nodes
        /// had gone when it was taken.
        pub(super) async fn dial(&self) -> anyhow::Result<(tokio::io::DuplexStream, u64)> {
            while self.coming.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let nodes_gone = super::nodes_gone();
            let mut ssh = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, self.ssh_port)).await?;
            self.dials.fetch_add(1, Ordering::SeqCst);
            let (ours, mut theirs) = tokio::io::duplex(256 * 1024);
            let carried = tokio::spawn(async move {
                let _ = tokio::io::copy_bidirectional(&mut ssh, &mut theirs).await;
            });
            self.handed.lock().unwrap().push(Handed::Task(carried.abort_handle()));
            Ok((ours, nodes_gone))
        }

        /// Datagrams to `to` through it, as the node hands them out: only
        /// to its machine's address, sent on to the same port on loopback,
        /// and what comes back from there as from that address.
        pub(super) fn datagrams(self: &Arc<Self>, to: SocketAddr) -> anyhow::Result<super::Datagrams> {
            let nodes_gone = super::nodes_gone();
            anyhow::ensure!(!self.refuse.load(Ordering::SeqCst), "every UDP port asked for is taken");
            anyhow::ensure!(
                to.ip() == self.at,
                "the tailnet's node does not have the host at the address its server gave"
            );
            let (ours, theirs) = UnixStream::pair()?;
            let udp = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
            udp.set_read_timeout(Some(Duration::from_millis(20)))?;
            let local = SocketAddr::new(Ipv4Addr::new(100, 64, 0, 1).into(), udp.local_addr()?.port());
            let server = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), to.port());
            let done = Arc::new(AtomicBool::new(false));
            let (mut reading, sending, stand_in, finished) =
                (ours.try_clone()?, udp.try_clone()?, Arc::clone(self), Arc::clone(&done));
            std::thread::spawn(move || {
                let (mut buf, mut chunk) = (Vec::new(), [0u8; 4096]);
                while let Ok(n @ 1..) = reading.read(&mut chunk) {
                    buf.extend_from_slice(&chunk[..n]);
                    while let Ok(Some((dest, payload, used))) = thinkterm_quic::relay::decode_frame(&buf) {
                        if dest != to {
                            stand_in.strays.fetch_add(1, Ordering::SeqCst);
                        } else if !stand_in.cut.load(Ordering::SeqCst) {
                            let _ = sending.send_to(&buf[payload], server);
                            stand_in.datagrams.fetch_add(1, Ordering::SeqCst);
                        }
                        buf.drain(..used);
                    }
                }
                finished.store(true, Ordering::SeqCst);
            });
            let (mut writing, stand_in) = (ours.try_clone()?, Arc::clone(self));
            std::thread::spawn(move || {
                let (mut datagram, mut frame) = ([0u8; 2048], Vec::new());
                while !done.load(Ordering::SeqCst) {
                    let Ok((n, from)) = udp.recv_from(&mut datagram) else {
                        continue;
                    };
                    if from != server || stand_in.cut.load(Ordering::SeqCst) {
                        continue;
                    }
                    frame.clear();
                    thinkterm_quic::relay::encode_frame(to, &datagram[..n], &mut frame).unwrap();
                    if writing.write_all(&frame).is_err() {
                        return;
                    }
                    stand_in.datagrams.fetch_add(1, Ordering::SeqCst);
                }
            });
            self.handed.lock().unwrap().push(Handed::Stream(ours));
            Ok(super::Datagrams { carrier: theirs.into(), local, nodes_gone })
        }

        /// As the node made anew: everything that went through it ends.
        pub(crate) fn restart(&self) {
            self.going();
            self.gone();
        }

        /// As the node on its way out: no longer the one in place, and what
        /// went through it still there for a moment.
        pub(crate) fn going(&self) {
            super::NODES_GONE.fetch_add(1, Ordering::SeqCst);
        }

        /// As the node stopped.
        pub(crate) fn gone(&self) {
            for handed in self.handed.lock().unwrap().drain(..) {
                match handed {
                    Handed::Stream(stream) => {
                        let _ = stream.shutdown(std::net::Shutdown::Both);
                    }
                    Handed::Task(task) => task.abort(),
                }
            }
        }
    }
}
