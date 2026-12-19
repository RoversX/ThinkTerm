//! The packet processing dataplane, as a tokio task.

use std::{
    collections::{HashMap, HashSet},
    convert::Infallible,
    ops::DerefMut,
    sync::{Arc, atomic::AtomicU32},
};

use tokio::sync::{Mutex, mpsc, watch};
use ts_packet::PacketMut;
use ts_transport::{DynEndpoint, OverlayTransportId, PeerId, UnderlayTransportId};
use ts_tunnel::NodeKeyPair;

use crate::{InboundResult, OutboundResult, underlay_router};

// NOTE(npry): this used to have unique types for each queue, but the names got confusing due to
// having to think about the cartesian product of PacketType x QueueDirection x Network
// (this is a "sender handle for receive packets on the overlay", vs. "receive handle for sender
// packets on the overlay", etc.). It wasn't always clear to distinguish what referred to the
// channel direction (sender/receiver) and what referred to the actual traffic kind (packets
// received _from_ the underlay are different from packets sent _to_ the underlay). So now we name
// the packet type here (to/from overlay/underlay) and use separate helper types to make the channel
// directions easier to name.

/// Packet batches sent to an overlay.
pub type ToOverlay = Vec<PacketMut>;
/// Packet batches received from an overlay.
pub type FromOverlay = (OverlayTransportId, Vec<PacketMut>);

/// ThinkTerm (peer pins): one ordered stream of socket lifecycle events and
/// packets, including FIN retransmits. A restarted netstack has a new epoch.
pub enum StackEvent {
    /// The netstack (re)started: pins of earlier epochs no longer hold.
    Started,
    /// A socket's source and target pair, pinned to the peer's stable ID.
    Bind(std::net::SocketAddr, std::net::SocketAddr, Arc<str>),
    /// An IP packet the netstack sends.
    Packet(PacketMut),
    /// The socket of this pair was reclaimed: its pin goes.
    Release(std::net::SocketAddr, std::net::SocketAddr),
    /// ThinkTerm (udp replies): an outbound UDP socket and its lifetime.
    UdpClient(
        std::net::SocketAddr,
        std::net::SocketAddr,
        std::sync::Weak<()>,
    ),
}
/// A [`StackEvent`] with the netstack epoch it belongs to.
pub type StackInput = (u64, StackEvent);

/// Packet batches sent to an underlay.
pub type ToUnderlay = (DynEndpoint, Vec<PacketMut>);
/// Packet batches received from an underlay.
pub type FromUnderlay = (UnderlayTransportId, DynEndpoint, Vec<PacketMut>);

/// A batch of disco packets received from an underlay transport.
pub type DiscoBatch = (UnderlayTransportId, DynEndpoint, Vec<PacketMut>);
/// A batch of stun packets received from an underlay transport.
pub type StunBatch = (UnderlayTransportId, DynEndpoint, Vec<PacketMut>);

/// Hashset where membership indicates that a peer has had activity recently and we should run
/// path discovery.
pub type ActivePeers = Arc<HashSet<PeerId>>;

/// Shorthand for a sender channel.
pub type Tx<T> = mpsc::UnboundedSender<T>;

/// Shorthand for a receiver channel.
pub type Rx<T> = mpsc::UnboundedReceiver<T>;

/// Transforms packets to make tailscale happen.
pub struct DataPlane {
    core_state: Mutex<CoreState>,
    poll_state: Mutex<PollState>,

    transports_changed: tokio::sync::Notify,

    // These are the senders handed out in new_*_transport, just held here so we can clone them, we
    // never send to them.
    underlay_down: Tx<FromUnderlay>,
    overlay_up: Tx<FromOverlay>,
    /// The netstack's ordered events and packets (see [`StackEvent`]).
    pub stack_input: Tx<StackInput>,

    next_underlay_transport: AtomicU32,
    next_overlay_transport: AtomicU32,
}

struct CoreState {
    stack_epoch: u64,
    /// The synchronous core of the data plane.
    sync: crate::DataPlane,

    /// Queues to write packets to overlay transports.
    overlay_transports: HashMap<OverlayTransportId, Tx<ToOverlay>>,
    /// Queues to write packets to underlay transports.
    underlay_transports: HashMap<UnderlayTransportId, Tx<ToUnderlay>>,

    /// Send handle for disco packets received from underlays.
    disco_out: Tx<DiscoBatch>,
    /// Send handle for stun packets received from underlays.
    stun_out: Tx<StunBatch>,

    /// Send handle for peer activity changes.
    peer_activity_out: watch::Sender<ActivePeers>,
}

/// State that must be held during async polling.
struct PollState {
    /// Queue for packets entering the data plane ("coming down") from overlay transports.
    from_overlay: Rx<FromOverlay>,
    from_stack: Rx<StackInput>,
    /// Queue for packets entering the data plane ("coming up") from underlay transports.
    from_underlay: Rx<FromUnderlay>,
}

impl DataPlane {
    /// Create a new data plane for a wireguard node key.
    ///
    /// The caller must configure overlay/underlay output queues for the data plane to be useful,
    /// otherwise all it can do is drop packets.
    ///
    /// The second and third elements of the return tuple are output queues for disco and
    /// STUN messages, respectively. The fourth element represents the set of peers with recent
    /// outgoing traffic, as tracked by the dataplane.
    pub fn new(
        my_key: NodeKeyPair,
    ) -> (
        Self,
        Rx<DiscoBatch>,
        Rx<StunBatch>,
        watch::Receiver<ActivePeers>,
    ) {
        let (stack_input, from_stack) = mpsc::unbounded_channel();
        let (overlay_up, overlay_down) = mpsc::unbounded_channel();
        let (underlay_down, underlay_up) = mpsc::unbounded_channel();

        let (disco_tx, disco_rx) = mpsc::unbounded_channel();
        let (stun_tx, stun_rx) = mpsc::unbounded_channel();
        let (peer_tx, peer_rx) = watch::channel(Default::default());

        let sync = crate::DataPlane::new(my_key);

        let dp = Self {
            underlay_down,
            overlay_up,
            stack_input,

            next_overlay_transport: Default::default(),
            next_underlay_transport: Default::default(),

            transports_changed: tokio::sync::Notify::new(),

            core_state: Mutex::new(CoreState {
                stack_epoch: 0,
                sync,
                stun_out: stun_tx,
                disco_out: disco_tx,
                peer_activity_out: peer_tx,
                overlay_transports: Default::default(),
                underlay_transports: Default::default(),
            }),

            poll_state: Mutex::new(PollState {
                from_overlay: overlay_down,
                from_stack,
                from_underlay: underlay_up,
            }),
        };

        (dp, disco_rx, stun_rx, peer_rx)
    }

    /// Allocate a new underlay transport.
    ///
    /// The channels handed back are for an underlay to receive messages from the dataplane
    /// (`ToUnderlay`) and send messages to the dataplane (`FromUnderlay`).
    pub async fn new_underlay_transport(
        &self,
    ) -> (UnderlayTransportId, Rx<ToUnderlay>, Tx<FromUnderlay>) {
        let id = self
            .next_underlay_transport
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .into();

        let (tx, rx) = mpsc::unbounded_channel();

        {
            let mut rest = self.core_state.lock().await;
            rest.underlay_transports.insert(id, tx);
        }

        self.transports_changed.notify_waiters();

        (id, rx, self.underlay_down.clone())
    }

    /// Allocate a new overlay transport.
    ///
    /// The channels handed back are for an overlay to send messages to the dataplane
    /// (`FromOverlay`) and receive messages from the dataplane (`ToOverlay`).
    pub async fn new_overlay_transport(
        &self,
    ) -> (OverlayTransportId, Tx<FromOverlay>, Rx<ToOverlay>) {
        let id = self
            .next_overlay_transport
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .into();

        let (tx, rx) = mpsc::unbounded_channel();

        {
            let mut rest = self.core_state.lock().await;
            rest.overlay_transports.insert(id, tx);
        }

        self.transports_changed.notify_waiters();

        (id, self.overlay_up.clone(), rx)
    }

    /// Send packets directly to an underlay transport by id.
    ///
    /// This is typically used to bypass the routing layer in order to directly send e.g. disco
    /// packets.
    pub async fn send_underlay(
        &self,
        underlay_transport_id: UnderlayTransportId,
        ep: DynEndpoint,
        buf: Vec<PacketMut>,
    ) -> bool {
        let state = self.core_state.lock().await;
        let Some(transport) = state.underlay_transports.get(&underlay_transport_id) else {
            return false;
        };

        transport.send((ep, buf)).is_ok()
    }

    /// Run the data plane forever, moving packets from the input queues to output queues.
    pub async fn run(&self) -> Infallible {
        loop {
            self.step().await;
        }
    }

    /// Run the data plane for a single step.
    #[tracing::instrument(skip_all)]
    pub async fn step(&self) {
        enum SelectResult {
            OverlayDown(FromOverlay),
            Stack(StackInput),
            UnderlayUp(FromUnderlay),
            TransportsChanged,
            Event,
        }

        // process in two phases:
        //
        // - SELECT: wait for underlying i/o or timer to make progress: don't lock the
        //      user-modifiable (core) state. self.transports_changed is used to break out of this
        //      state if the caller changes the underlying transports
        // - UPDATE: lock the user-modifiable state and actually write out the packets produced
        //      in the SELECT phase (if any)
        //
        // designed this way to ensure that users can add and remove transports at any time without
        // having to wait for the network or a timer to make progress (which may never happen)

        let select_result = {
            let next_event = {
                let state = self.core_state.lock().await;
                state.sync.next_event()
            };

            let mut poll_state = self.poll_state.lock().await;

            let PollState {
                from_overlay: overlay_down,
                from_stack,
                from_underlay: underlay_up,
                ..
            } = &mut *poll_state;

            tokio::select! {
                Some(event) = from_stack.recv() => SelectResult::Stack(event),
                overlay_pkts = overlay_down.recv() => {
                    let (overlay_id, overlay_pkts) = overlay_pkts.unwrap();
                    tracing::trace!(n_overlay_pkts = overlay_pkts.len());

                    SelectResult::OverlayDown((overlay_id, overlay_pkts))
                }

                underlay_pkts = underlay_up.recv() => {
                    let (id, ep, underlay_pkts) = underlay_pkts.unwrap();
                    tracing::trace!(underlay_id = ?id, from_ep = ?ep, n_underlay_pkts = underlay_pkts.len());

                    SelectResult::UnderlayUp((id, ep, underlay_pkts))
                }

                _ = self.transports_changed.notified() => {
                    tracing::trace!("transports changed");

                    SelectResult::TransportsChanged
                }

                _ = option_sleep_until(next_event.map(Into::into)) => {
                    tracing::trace!("event");

                    SelectResult::Event
                }
            }
        };

        let mut core = self.core_state.lock().await;

        // To avoid cloning the active peer map repeatedly to compare it against the last state,
        // compare the length before and after processing packets. It can only grow unless a GC ran
        // (in process_events), so in all other cases no length change means no change at all.
        let active_peer_count = core.sync.active_peers.len();
        let mut possible_gc = false;

        let (to_peers, to_local) = match select_result {
            SelectResult::Stack((epoch, event)) => match event {
                StackEvent::Started if epoch > core.stack_epoch => {
                    core.stack_epoch = epoch;
                    core.sync.tcp_pins.reset();
                    core.sync.udp_flows = Default::default(); // ThinkTerm (udp replies)
                    return;
                }
                _ if epoch != core.stack_epoch => return,
                StackEvent::Started => return,
                StackEvent::Bind(local, remote, peer) => {
                    core.sync.tcp_pins.bind(local, remote, peer);
                    return;
                }
                StackEvent::Release(local, remote) => {
                    core.sync.tcp_pins.release(local, remote);
                    return;
                }
                StackEvent::UdpClient(local, remote, live) => {
                    core.sync.udp_flows.bind(local, remote, live);
                    return;
                }
                StackEvent::Packet(packet) => {
                    let OutboundResult { to_peers, loopback } =
                        core.sync.process_outbound(vec![packet]);
                    (Some(to_peers), Some(loopback))
                }
            },
            SelectResult::OverlayDown((_overlay_id, overlay_down)) => {
                let OutboundResult { to_peers, loopback } =
                    core.sync.process_outbound(overlay_down);

                (Some(to_peers), Some(loopback))
            }
            SelectResult::UnderlayUp((underlay_id, ep, pkts)) => {
                let InboundResult {
                    to_local,
                    to_peers,
                    disco,
                    stun,
                } = core.sync.process_inbound(pkts);

                if !disco.is_empty()
                    && core
                        .disco_out
                        .send((underlay_id, ep.clone(), disco))
                        .is_err()
                {
                    tracing::warn!("disco packets dropped: no receiver");
                }

                if !stun.is_empty() && core.stun_out.send((underlay_id, ep, stun)).is_err() {
                    tracing::warn!("stun packets dropped: no receiver");
                }

                (Some(to_peers), Some(to_local))
            }
            SelectResult::Event => {
                let to_peers = core.sync.process_events();
                possible_gc = true;

                (Some(to_peers), None)
            }
            SelectResult::TransportsChanged => (None, None),
        };

        if possible_gc || core.sync.active_peers.len() != active_peer_count {
            // only consider membership in the map for whether the peer should be considered
            // active, time-based expiration is only enforced by gc.
            let new_active_peers = core
                .sync
                .active_peers
                .keys()
                .copied()
                .collect::<HashSet<_>>();

            core.peer_activity_out.send_if_modified(|cur| {
                if &new_active_peers == cur.as_ref() {
                    tracing::trace!("no active peers change");
                    return false;
                }

                tracing::trace!("active peers updated");

                *cur = Arc::new(new_active_peers);
                true
            });
        }

        if let Some(to_peers) = to_peers {
            write_to_underlay(&mut core, to_peers).await;
        }

        if let Some(to_local) = to_local {
            write_to_overlay(&mut core, to_local).await;
        }
    }

    /// Get a mutable reference to the inner [`crate::DataPlane`].
    ///
    /// Primarily intended for mutating the routing tables.
    ///
    /// The returned value is a mutex guard, so limit how long it's held.
    pub async fn inner(&self) -> impl DerefMut<Target = crate::DataPlane> {
        let core = self.core_state.lock().await;
        tokio::sync::MutexGuard::map(core, |x| &mut x.sync)
    }
}

// ThinkTerm (closed queues): a transport whose receiver is gone loses what is routed to it,
// and leaves the map, instead of panicking the dataplane. Routes lead to a transport until
// they are redone: a direct path's actor that was made anew left its queue closed, and the
// dataplane, restarted empty, passed nothing more. A transport not in the map has its
// packets dropped, as upstream does with one it never had; a closed queue never opens again.
async fn write_to_overlay(
    slf: &mut CoreState,
    packets: HashMap<OverlayTransportId, Vec<PacketMut>>,
) {
    for (id, packets) in packets {
        if let Some(queue) = slf.overlay_transports.get(&id) {
            tracing::trace!(overlay_id = ?id, n_packets = packets.len(), "overlay packets");
            if let Err(lost) = queue.send(packets) {
                tracing::warn!(
                    overlay_id = ?id,
                    n_packets = lost.0.len(),
                    "overlay transport gone, packets dropped"
                );
                slf.overlay_transports.remove(&id);
            }
        }
    }
}

async fn write_to_underlay(slf: &mut CoreState, packets: underlay_router::outbound::Result) {
    for ((tid, endpoint), packets) in packets {
        tracing::trace!(underlay_id = ?tid, ?endpoint, n_packets = packets.len(), "underlay data packets");

        if let Some(queue) = slf.underlay_transports.get(&tid) {
            // ThinkTerm (closed queues): no endpoint in the warning, as it is an address.
            if let Err(lost) = queue.send((endpoint, packets)) {
                tracing::warn!(
                    underlay_id = ?tid,
                    n_packets = lost.0.1.len(),
                    "underlay transport gone, packets dropped"
                );
                slf.underlay_transports.remove(&tid);
            }
        }
    }
}

async fn option_sleep_until(deadline: Option<tokio::time::Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline).await,
        None => core::future::pending().await,
    }
}

// ThinkTerm (closed queues): the tests are ours.
#[cfg(test)]
mod closed_queue_tests {
    use super::*;

    fn batch(n: u8) -> Vec<PacketMut> {
        (0..n).map(|i| PacketMut::from(vec![i; 20])).collect()
    }

    #[tokio::test]
    async fn an_underlay_transport_gone_loses_its_packets_and_leaves() {
        let (dp, _disco, _stun, _peers) = DataPlane::new(NodeKeyPair::random());
        let (gone, gone_rx, _) = dp.new_underlay_transport().await;
        let (kept, mut kept_rx, _) = dp.new_underlay_transport().await;
        // As a direct path's actor made anew drops the queue it had.
        drop(gone_rx);
        let to = DynEndpoint::derp(NodeKeyPair::random().public);

        // Twice: the second time it is no longer there to send to.
        for _ in 0..2 {
            let mut core = dp.core_state.lock().await;
            let packets = HashMap::from([
                ((gone, to.clone()), batch(2)),
                ((kept, to.clone()), batch(3)),
            ]);
            write_to_underlay(&mut core, packets).await;
            assert!(!core.underlay_transports.contains_key(&gone));
            assert!(core.underlay_transports.contains_key(&kept));
            drop(core);
            let (_, got) = kept_rx.try_recv().expect("the other transport's packets");
            assert_eq!(got.len(), 3);
        }
        assert!(!dp.send_underlay(gone, to, batch(1)).await);
    }

    #[tokio::test]
    async fn an_overlay_transport_gone_loses_its_packets_and_leaves() {
        let (dp, _disco, _stun, _peers) = DataPlane::new(NodeKeyPair::random());
        let (gone, _, gone_rx) = dp.new_overlay_transport().await;
        let (kept, _, mut kept_rx) = dp.new_overlay_transport().await;
        drop(gone_rx);

        for _ in 0..2 {
            let mut core = dp.core_state.lock().await;
            write_to_overlay(
                &mut core,
                HashMap::from([(gone, batch(2)), (kept, batch(3))]),
            )
            .await;
            assert!(!core.overlay_transports.contains_key(&gone));
            assert!(core.overlay_transports.contains_key(&kept));
            drop(core);
            let got = kept_rx.try_recv().expect("the other transport's packets");
            assert_eq!(got.len(), 3);
        }
    }
}
