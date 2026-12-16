use core::time::Duration;
use std::{collections::HashMap, time::Instant};

use itertools::Itertools;
use ts_keys::{NodeKeyPair, NodePublicKey};
use ts_packet::PacketMut;
use ts_time::{Handle, Scheduler, TimeRange};

use crate::{
    config::{PeerConfig, PeerId},
    handshake::{HANDSHAKE_RETRY_TIMEOUT, Handshake, ReceivedHandshake, TimeoutError},
    ids::IdMap,
    macs::MACReceiver,
    messages::{HandshakeResponse, Message, MessageMut, SessionId},
    queue::Queue,
    session::Session,
    time::TAI64NClock,
};

/// If an endpoint hasn't sent any packets to a peer for `KEEPALIVE_TIMEOUT` after receiving a
/// packet from that peer, it must send an empty keepalive message so that the peer can distinguish
/// lack of activity from loss of session.
/// See: WireGuard spec, section 6.5
const KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(10);

/// ThinkTerm (no answer): once data has gone to a peer and nothing has come back from it for this
/// long, its session is taken to be gone -- the peer restarted and forgot it, or the way to it
/// went -- and a new handshake starts: KEEPALIVE_TIMEOUT plus REKEY_TIMEOUT, as WireGuard's own
/// timer has it (the kernel's wg_expired_new_handshake, wireguard-go's expiredNewHandshake). A
/// peer that is there answers sooner, with a keepalive when it has nothing else to send.
pub(crate) const NO_ANSWER_TIMEOUT: Duration =
    Duration::from_secs(KEEPALIVE_TIMEOUT.as_secs() + HANDSHAKE_RETRY_TIMEOUT.as_secs());

/// ThinkTerm (no answer): how much later than NO_ANSWER_TIMEOUT the check may run, so that it
/// can share a wakeup with another event.
const NO_ANSWER_SLACK: Duration = Duration::from_millis(500);

struct Peer {
    config: PeerConfig,
    session: Session,
    handshake: Handshake,
    queue: Queue,
    keepalive: Option<Handle<Event>>,
    send_another_keepalive: bool,
    /// ThinkTerm (no answer): due NO_ANSWER_TIMEOUT after the first data sent since anything came
    /// from the peer; dropped, which cancels it, as soon as something does.
    no_answer: Option<Handle<Event>>,
}

impl From<PeerConfig> for Peer {
    fn from(config: PeerConfig) -> Self {
        let handshake = Handshake::new(&config.key);
        Self {
            config,
            handshake,

            session: Default::default(),
            keepalive: None,
            queue: Default::default(),
            send_another_keepalive: false,
            no_answer: None,
        }
    }
}

/// ThinkTerm (no answer): whether `packets`, not yet encrypted, carry data rather than only
/// keepalives (empty packets), which wait for no answer.
fn carry_data(packets: &[PacketMut]) -> bool {
    packets.iter().any(|packet| !packet.is_empty())
}

impl Peer {
    /// ThinkTerm (no answer): data went to the peer. Unless an answer is awaited already, one is
    /// due within NO_ANSWER_TIMEOUT.
    fn await_answer(&mut self, endpoint: &mut EndpointState, now: Instant) {
        if !endpoint.no_answer_handshake || self.no_answer.is_some() {
            return;
        }
        let due = now + NO_ANSWER_TIMEOUT;
        let tr = TimeRange::new(due, due + NO_ANSWER_SLACK);
        self.no_answer = Some(endpoint.scheduler.add(tr, Event::NoAnswer(self.config.id)));
    }

    /// ThinkTerm (no answer): an authenticated packet came from the peer -- transport data, a
    /// keepalive, a handshake -- so it is there.
    fn answered(&mut self) {
        self.no_answer = None;
    }

    /// ThinkTerm (no answer): data went to the peer and nothing has come back from it for
    /// NO_ANSWER_TIMEOUT: a new handshake, unless one of ours is in flight already, retrying by
    /// itself. The session goes on meanwhile, both ways. Due again only after more data goes,
    /// so a peer gone for good is asked no more often than a handshake retries.
    fn no_answer(&mut self, endpoint: &mut EndpointState, now: Instant, out: &mut EventResult) {
        self.no_answer = None;
        if self.handshake.is_initiated() {
            return;
        }
        tracing::warn!(
            peer_id = ?self.config.id,
            "nothing back from the peer for {}s after data: a new handshake",
            NO_ANSWER_TIMEOUT.as_secs()
        );
        let packet = self.handshake.initiate(endpoint, &self.config, now);
        out.queue_to_peer(self.config.id, [packet]);
    }

    fn schedule_keepalive(&mut self, scheduler: &mut Scheduler<Event>, now: Instant) {
        if self.keepalive.is_some() {
            self.send_another_keepalive = true;
            return;
        }
        let tr = TimeRange::new_around(now + KEEPALIVE_TIMEOUT, Duration::from_secs(1));
        self.keepalive = Some(scheduler.add(tr, Event::MaybeSendKeepalive(self.config.id)));
    }

    // TODO: consider replacing outparam with plain SendResult that supports merging.
    fn send(
        &mut self,
        endpoint: &mut EndpointState,
        mut packets: Vec<PacketMut>,
        now: Instant,
        out: &mut SendResult,
    ) {
        self.check_invariants(now);

        let data = carry_data(&packets);
        match self.session.send(&mut packets, now) {
            Ok(_) => {
                tracing::trace!("enqueueing packets to peer");
                out.queue_to_peer(self.config.id, packets);
                if data {
                    self.await_answer(endpoint, now);
                }
            }
            Err(_) => {
                self.queue.append(packets);
            }
        }

        self.maybe_start_handshake(endpoint, now, out);
    }

    #[tracing::instrument(skip_all, fields(?session_id, n_packets = packets.len()))]
    fn recv(
        &mut self,
        endpoint: &mut EndpointState,
        session_id: SessionId,
        mut packets: Vec<PacketMut>,
        now: Instant,
        out: &mut RecvResult,
    ) {
        self.check_invariants(now);

        let mut dropped = 0;
        packets.retain_mut(|packet| match MessageMut::try_from(packet.as_mut()) {
            Err(()) => {
                tracing::trace!("dropping invalid packet");
                dropped += 1;
                false
            }
            Ok(MessageMut::TransportDataHeader(_)) => true,
            Ok(MessageMut::HandshakeResponse(resp)) => {
                self.recv_handshake_response(endpoint, resp, now, out);
                false
            }
            Ok(MessageMut::CookieReply(resp)) => {
                self.handshake.cookie_reply(resp);
                false
            }
            Ok(MessageMut::HandshakeInitiation(_)) => {
                debug_assert!(
                    false,
                    "handshake initiations should have been filtered out prior to calling recv"
                );
                tracing::warn!("unexpected handshake init in recv");
                false
            }
        });

        if dropped > 0 {
            tracing::trace!(n_dropped = dropped, "dropped packets");
        }

        self.recv_transport_data(endpoint, session_id, packets, now, out);
    }

    fn recv_handshake_response(
        &mut self,
        endpoint: &mut EndpointState,
        packet: &mut HandshakeResponse,
        now: Instant,
        out: &mut RecvResult,
    ) {
        let Some(session) = self.handshake.finish(packet, endpoint, &self.config, now) else {
            tracing::error!("handshake failed to complete");
            return;
        };
        self.answered();

        self.session
            .activate(endpoint, self.config.id, session, now);
        let mut packets = self.queue.drain();
        if packets.is_empty() {
            // Initiator must transmit one packet to confirm session. If there are none queued,
            // send a keepalive.
            packets.push(PacketMut::new(0));
        }
        let data = carry_data(&packets);
        // Session was just activated, so can always send.
        self.session.send(&mut packets, now).unwrap();
        out.queue_to_peer(self.config.id, packets);
        if data {
            self.await_answer(endpoint, now);
        }
    }

    fn recv_transport_data(
        &mut self,
        endpoint: &mut EndpointState,
        session_id: SessionId,
        packets: Vec<PacketMut>,
        now: Instant,
        out: &mut RecvResult,
    ) {
        if let Some(recv) = self.session.get_recv(session_id, now) {
            let packets = recv.decrypt(packets);
            if !packets.is_empty() {
                self.answered();
                out.queue_to_local(self.config.id, packets);
                self.schedule_keepalive(&mut endpoint.scheduler, now);
                self.maybe_start_handshake(endpoint, now, out);
            }
            return;
        }

        let Some(tentative_id) = self.handshake.session_id() else {
            return;
        };
        if tentative_id != session_id {
            return;
        }
        let Some((session, packets)) = self.handshake.confirm(packets) else {
            return;
        };
        self.answered();

        out.queue_to_local(self.config.id, packets);
        self.schedule_keepalive(&mut endpoint.scheduler, now);

        self.session
            .activate(endpoint, self.config.id, session, now);
        let mut packets = self.queue.drain();
        if !packets.is_empty() {
            let data = carry_data(&packets);
            // Session was just activated, so can always send.
            self.session.send(&mut packets, now).unwrap();
            out.queue_to_peer(self.config.id, packets);
            if data {
                self.await_answer(endpoint, now);
            }
        }
    }

    fn respond_to_handshake(
        &mut self,
        endpoint: &mut EndpointState,
        handshake: ReceivedHandshake,
        now: Instant,
        out: &mut RecvResult,
    ) {
        let packet = self
            .handshake
            .respond(handshake, endpoint, &self.config, now);
        if let Some(packet) = packet {
            // ThinkTerm (no answer): an initiation taken -- not a replay -- is the peer there.
            self.answered();
            out.queue_to_peer(self.config.id, [packet]);
        }
    }

    #[tracing::instrument(skip_all, fields(now, peer_id = ?self.config.id))]
    fn handshake_timeout(
        &mut self,
        endpoint: &mut EndpointState,
        now: Instant,
        out: &mut EventResult,
    ) {
        self.check_invariants(now);

        match self.handshake.timeout(endpoint, &self.config, now) {
            Ok(packet) => out.queue_to_peer(self.config.id, [packet]),
            Err(TimeoutError::WrongHandshakeState) => {}
            Err(TimeoutError::HandshakeTimeout) => {
                tracing::warn!("timeout while waiting for handshake response");
                self.queue.clear();
            }
        }
    }

    fn send_keepalive(
        &mut self,
        endpoint: &mut EndpointState,
        now: Instant,
        out: &mut EventResult,
    ) {
        let Some(packet) = self.session.send_keepalive(now) else {
            tracing::trace!("send keepalive: session expired, skipping");
            return;
        };
        out.queue_to_peer(self.config.id, [packet]);

        self.keepalive = None;

        if self.send_another_keepalive {
            self.schedule_keepalive(&mut endpoint.scheduler, now);
            self.send_another_keepalive = false;
        }
    }

    fn cleanup_expired(&mut self, now: Instant) {
        self.check_invariants(now);
        self.session.cleanup_expired(now);
        self.handshake.cleanup_expired(now);
        // We may have packets queued that were waiting on session confirmation from the initiator.
        if !self.handshake.is_active() {
            self.queue.clear();
        }
    }

    fn shutdown(&mut self) {
        // TODO: should this just be a Drop impl instead of an explicit shutdown that leaves a moribund value?
        self.session.deactivate();
        self.handshake.abandon();
        self.keepalive = None;
        self.no_answer = None;
    }

    #[tracing::instrument(skip_all, fields(now, peer_id = ?self.config.id))]
    fn maybe_start_handshake(
        &mut self,
        endpoint: &mut EndpointState,
        now: Instant,
        out: &mut impl QueueToPeer,
    ) {
        if self.handshake.is_active() {
            tracing::trace!("handshake is already in flight, bail");
            return;
        }

        if !self.session.needs_rotation(now) {
            tracing::trace!("session does not need new handshake");
            return;
        }

        let packet = self.handshake.initiate(endpoint, &self.config, now);
        out.queue_to_peer(self.config.id, [packet]);
    }

    fn check_invariants(&self, now: Instant) {
        if !cfg!(debug_assertions) {
            return;
        }
        if !self.queue.is_empty() {
            assert!(
                !self.session.is_active(now),
                "peer {:?}: packets in queue with active session",
                self.config.id
            );

            assert!(
                self.handshake.is_active(),
                "peer {:?}: packets in queue with no handshake in flight",
                self.config.id
            );
        }
    }
}

/// A WireGuard endpoint capable of communicating with multiple remote peers.
pub struct Endpoint {
    state: EndpointState,
    peers: HashMap<PeerId, Peer>,
}

pub struct EndpointState {
    pub my_key: NodeKeyPair,

    pub my_cookie: MACReceiver,
    pub ids: IdMap,
    pub timestamps: TAI64NClock,
    pub scheduler: Scheduler<Event>,
    /// ThinkTerm (no answer): whether data left unanswered starts a new handshake (see
    /// [`Endpoint::set_no_answer_handshake`]).
    pub no_answer_handshake: bool,
}

impl From<NodeKeyPair> for EndpointState {
    fn from(my_key: NodeKeyPair) -> Self {
        let my_cookie = MACReceiver::new(&my_key.public);
        Self {
            my_key,
            my_cookie,
            ids: IdMap::default(),
            timestamps: TAI64NClock::default(),
            scheduler: Scheduler::default(),
            no_answer_handshake: true,
        }
    }
}

impl Endpoint {
    /// Construct a new endpoint with the given keypair.
    pub fn new(my_key: NodeKeyPair) -> Self {
        Self {
            state: my_key.into(),
            peers: HashMap::new(),
        }
    }

    /// Insert a peer if it doesn't exist, otherwise update the peer with the given `cfg.id`
    /// with the given config.
    ///
    /// Returns the old [`PeerConfig`] if there was one.
    ///
    /// # Panics
    ///
    /// If the [`NodePublicKey`] in the new [`PeerConfig`] collides with an existing key
    /// for a different [`PeerId`].
    pub fn upsert_peer(&mut self, mut cfg: PeerConfig) -> Option<PeerConfig> {
        match self.peers.get_mut(&cfg.id) {
            Some(peer) => {
                if peer.config.key != cfg.key {
                    self.state.ids.remove_peer(&peer.config.key);
                    self.state.ids.add_peer(cfg.id, &cfg.key);
                }

                core::mem::swap(&mut peer.config, &mut cfg);
                Some(cfg)
            }
            None => {
                if !self.state.ids.add_peer(cfg.id, &cfg.key) {
                    panic!("nodekey collision");
                }

                self.peers.insert(cfg.id, Peer::from(cfg));
                None
            }
        }
    }

    /// Remove the given peer.
    ///
    /// Returns whether the peer in question existed.
    pub fn remove_peer(&mut self, peer: PeerId) -> bool {
        match self.peers.remove(&peer) {
            None => false,
            Some(mut peer) => {
                peer.shutdown();
                self.state.ids.remove_peer(&peer.config.key);
                true
            }
        }
    }

    /// ThinkTerm (handshake replay). Forget the peer's sessions and any handshake in flight,
    /// as removing it and adding it back would, so that the next packet sent to it starts a new
    /// handshake; but keep what guards against a replayed handshake -- the last initiation taken
    /// from it, see [`Handshake::respond`] -- and any cookie it gave. Removed and added back, it
    /// would take an initiation of its seen before as new, once.
    ///
    /// Returns whether the peer in question existed.
    pub fn restart_peer(&mut self, peer: PeerId) -> bool {
        let Some(peer) = self.peers.get_mut(&peer) else {
            return false;
        };
        peer.shutdown();
        // What waited for the session forgotten goes with it, as with a peer removed.
        peer.queue.clear();
        peer.send_another_keepalive = false;
        true
    }

    /// ThinkTerm (no answer): whether data that goes to a peer and gets nothing back from it for
    /// 15 seconds starts a new handshake, as in WireGuard: on unless turned off here, by a
    /// caller that sees to that itself (thinkterm-wireguard's engine, which tries a server's
    /// other addresses then too).
    pub fn set_no_answer_handshake(&mut self, on: bool) {
        self.state.no_answer_handshake = on;
        if !on {
            for peer in self.peers.values_mut() {
                peer.no_answer = None;
            }
        }
    }

    /// Send packets to peers.
    pub fn send(
        &mut self,
        now: Instant,
        packets: impl IntoIterator<Item = (PeerId, Vec<PacketMut>)>,
    ) -> SendResult {
        let mut ret = SendResult::default();
        for (peer_id, packets) in packets {
            let Some(peer) = self.peers.get_mut(&peer_id) else {
                tracing::warn!(?peer_id, "no peer stored for id");
                continue;
            };

            tracing::debug!(
                ?peer_id,
                n_packets = packets.len(),
                "processing send packets"
            );

            peer.send(&mut self.state, packets, now, &mut ret);
        }
        ret
    }

    /// Receive packets from peers.
    pub fn recv(
        &mut self,
        now: Instant,
        packets: impl IntoIterator<Item = PacketMut>,
    ) -> RecvResult {
        let mut ret = RecvResult::default();

        let mut packets = packets.into_iter().into_group_map_by(|packet| {
            u32::from(
                Message::try_from(packet.as_ref())
                    .ok()
                    .and_then(|message| message.receiver_id())
                    .unwrap_or_default(),
            )
        });

        let handshakes = packets.remove(&0).unwrap_or_default();
        if !handshakes.is_empty() {
            tracing::trace!(n = handshakes.len(), "processing handshakes");
        }

        for packet in handshakes {
            self.process_one_handshake(packet, now, &mut ret);
        }

        tracing::trace!(n = packets.len(), "processing packets");

        for (session_id, packets) in packets {
            let session_id = session_id.into();

            let Some(peer_id) = self.state.ids.get_by_session_id(&session_id) else {
                tracing::warn!(?session_id, "session not found");
                continue;
            };
            let Some(peer) = self.peers.get_mut(&peer_id) else {
                tracing::warn!(?peer_id, "no peer found");
                continue;
            };

            peer.recv(&mut self.state, session_id, packets, now, &mut ret);
        }

        ret
    }

    fn process_one_handshake(&mut self, packet: PacketMut, now: Instant, out: &mut RecvResult) {
        let Some(handshake) =
            ReceivedHandshake::new(packet, &self.state.my_key, &self.state.my_cookie)
        else {
            tracing::error!("parsing received handshake failed");
            return;
        };

        let Some(peer_id) = self.state.ids.get_by_nodekey(&handshake.peer_static()) else {
            tracing::error!(peer_key = %handshake.peer_static(), "no peer id stored for peer's key");
            return;
        };
        let Some(peer) = self.peers.get_mut(&peer_id) else {
            tracing::error!(?peer_id, "no peer entry for peer id");
            return;
        };

        peer.respond_to_handshake(&mut self.state, handshake, now, out)
    }

    /// Dispatch time-based events that are due to occur at or before the given instant.
    ///
    /// Use [`Endpoint::next_event`] to know when to call dispatch_events. It is inefficient but
    /// harmless to call it more frequently than specified by [`Endpoint::next_event`].
    pub fn dispatch_events(&mut self, now: Instant) -> EventResult {
        let mut out = EventResult::default();
        for event in self.state.scheduler.dispatch(now) {
            match event {
                Event::HandshakeTimeout(peer_id) => {
                    let Some(peer) = self.peers.get_mut(&peer_id) else {
                        continue;
                    };
                    peer.handshake_timeout(&mut self.state, now, &mut out);
                }
                Event::MaybeSendKeepalive(peer_id) => {
                    let Some(peer) = self.peers.get_mut(&peer_id) else {
                        continue;
                    };
                    peer.send_keepalive(&mut self.state, now, &mut out);
                }
                Event::ExpireSession(peer_id) => {
                    let Some(peer) = self.peers.get_mut(&peer_id) else {
                        continue;
                    };
                    peer.cleanup_expired(now);
                }
                Event::NoAnswer(peer_id) => {
                    let Some(peer) = self.peers.get_mut(&peer_id) else {
                        continue;
                    };
                    peer.no_answer(&mut self.state, now, &mut out);
                }
            }
        }
        out
    }

    /// Returns the next time range in which [`Endpoint::dispatch_events`] should next be called to
    /// dispatch events.
    ///
    /// [`Endpoint::dispatch_events`] should be called at some point in the returned [`TimeRange`]
    /// to keep the wireguard state machine functioning correctly.
    ///
    /// See [`Scheduler::next_dispatch_range`] for additional details.
    pub fn next_event(&self) -> Option<TimeRange> {
        self.state.scheduler.next_dispatch_range()
    }

    /// Return the node key for the selected peer.
    pub fn peer_key(&self, id: PeerId) -> Option<NodePublicKey> {
        let peer = self.peers.get(&id)?;
        Some(peer.config.key)
    }

    /// Return the peer id that has the selected node key.
    pub fn peer_id(&self, key: NodePublicKey) -> Option<PeerId> {
        self.state.ids.get_by_nodekey(&key)
    }
}

trait QueueToPeer {
    fn queue_to_peer(&mut self, peer: PeerId, packets: impl IntoIterator<Item = PacketMut>);
}

/// The outcome of attempting to send packets to peers.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct SendResult {
    /// Packets to be sent to remote peers.
    pub to_peers: HashMap<PeerId, Vec<PacketMut>>,
}

impl QueueToPeer for SendResult {
    fn queue_to_peer(&mut self, peer: PeerId, packets: impl IntoIterator<Item = PacketMut>) {
        self.to_peers.entry(peer).or_default().extend(packets);
    }
}

/// The outcome of processing received packets.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct RecvResult {
    /// Valid packets from peers to be delivered locally.
    pub to_local: HashMap<PeerId, Vec<PacketMut>>,
    /// Packets to be sent to remote peers.
    pub to_peers: HashMap<PeerId, Vec<PacketMut>>,
}

impl RecvResult {
    fn queue_to_local(&mut self, peer: PeerId, packets: impl IntoIterator<Item = PacketMut>) {
        self.to_local
            .entry(peer)
            .or_default()
            .extend(packets.into_iter().filter(|p| !p.is_empty()));
    }
}

impl QueueToPeer for RecvResult {
    fn queue_to_peer(&mut self, peer: PeerId, packets: impl IntoIterator<Item = PacketMut>) {
        self.to_peers.entry(peer).or_default().extend(packets);
    }
}

/// The outcome of processing an Event.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct EventResult {
    /// Packets to be sent to remote peers.
    pub to_peers: HashMap<PeerId, Vec<PacketMut>>,
}

impl QueueToPeer for EventResult {
    fn queue_to_peer(&mut self, peer: PeerId, packets: impl IntoIterator<Item = PacketMut>) {
        self.to_peers.entry(peer).or_default().extend(packets);
    }
}

/// An event that Endpoint needs to know about.
#[derive(Debug, Eq, PartialEq, PartialOrd, Ord, Copy, Clone)]
pub enum Event {
    /// Didn't receive a response to a handshake initiation.
    HandshakeTimeout(PeerId),
    /// Send a keepalive packet, if there was no recent outgoing traffic.
    MaybeSendKeepalive(PeerId),
    /// Clean up expired session state.
    ExpireSession(PeerId),
    /// ThinkTerm (no answer): data went to the peer, and nothing has come back for 15 seconds.
    NoAnswer(PeerId),
}

#[cfg(test)]
mod tests {
    use zerocopy::TryFromBytes;

    use super::*;
    use crate::{
        config::PeerConfig,
        handshake::{HANDSHAKE_FAILURE_TIMEOUT, HANDSHAKE_RETRY_TIMEOUT},
        messages::{HandshakeInitiation, TransportDataHeader},
        session::SESSION_LIFETIME,
    };

    /// Matches different shapes of packets.
    #[derive(Clone)]
    enum PacketMatcher {
        /// Packet must be byte for byte identical to an expected packet.
        Exact(PacketMut),
        /// Packet must have the right size for a handshake initiation message.
        HandshakeInitiation,
        /// Packet must have the right size for a handshake response message.
        HandshakeResponse,
        /// Packet must be large enough to potentially be an encrypted transport data message.
        TransportData,
    }

    impl PacketMatcher {
        fn assert_matches(&self, packet: &PacketMut) {
            match self {
                PacketMatcher::Exact(want) => assert_eq!(want, packet),
                PacketMatcher::HandshakeInitiation => {
                    HandshakeInitiation::try_ref_from_bytes(packet.as_ref()).unwrap();
                }
                PacketMatcher::HandshakeResponse => {
                    HandshakeResponse::try_ref_from_bytes(packet.as_ref()).unwrap();
                }
                PacketMatcher::TransportData => {
                    TransportDataHeader::try_ref_from_prefix(packet.as_ref()).unwrap();
                }
            }
        }
    }

    impl From<PacketMut> for PacketMatcher {
        fn from(v: PacketMut) -> Self {
            PacketMatcher::Exact(v)
        }
    }

    /// Create a test packet consisting of four copies of the given byte.
    pub fn packet(v: u8) -> PacketMut {
        PacketMut::from(vec![v; 4])
    }

    /// A clock that creates instants relative to an arbitrary start point.
    struct TestClock {
        start: Instant,
    }

    impl TestClock {
        pub fn new() -> Self {
            Self {
                start: Instant::now(),
            }
        }

        /// Return an instant that is the given number of seconds after the arbitrary epoch.
        pub fn at(&self, secs: u64) -> Instant {
            self.start + Duration::from_secs(secs)
        }

        /// The same, in milliseconds.
        pub fn at_ms(&self, ms: u64) -> Instant {
            self.start + Duration::from_millis(ms)
        }
    }

    /// Test helper for a pair of endpoints configured to talk to each other.
    ///
    /// As the endpoints send and receive traffic, the helper keeps track of what
    /// packets are currently "on the wire" between the peers in each direction, as well
    /// as the cleartext packets that have been delivered locally to each endpoint.
    ///
    /// Assertion helpers let tests inspect the packets on the wire that have not yet
    /// been received by the destination peer, as well as the post-decryption delivered
    /// packets.
    struct EndpointPair {
        a: Endpoint,
        b: Endpoint,

        a_to_b: Vec<PacketMut>,
        b_to_a: Vec<PacketMut>,

        received_at_a: Vec<PacketMut>,
        received_at_b: Vec<PacketMut>,

        // ThinkTerm (no answer): what B is made anew from (restart_b).
        key_a: NodeKeyPair,
        key_b: NodeKeyPair,
        psk: crate::Psk,
    }

    impl EndpointPair {
        pub fn new() -> Self {
            let key_a = NodeKeyPair::random();
            let key_b = NodeKeyPair::random();
            let mut a = Endpoint::new(key_a.clone());
            let mut b = Endpoint::new(key_b.clone());
            let psk = rand::random();
            assert!(
                a.upsert_peer(PeerConfig::new(PeerId(1), key_b.public, psk))
                    .is_none()
            );
            assert!(
                b.upsert_peer(PeerConfig::new(PeerId(1), key_a.public, psk))
                    .is_none()
            );
            Self {
                a,
                b,
                a_to_b: Vec::new(),
                b_to_a: Vec::new(),
                received_at_a: Vec::new(),
                received_at_b: Vec::new(),
                key_a,
                key_b,
                psk,
            }
        }

        /// ThinkTerm (no answer): B's process is made anew: its endpoint has the same key and
        /// knows A, and nothing of their sessions. What was on the wire is gone.
        pub fn restart_b(&mut self) {
            let mut b = Endpoint::new(self.key_b.clone());
            assert!(
                b.upsert_peer(PeerConfig::new(PeerId(1), self.key_a.public, self.psk))
                    .is_none()
            );
            self.b = b;
            self.a_to_b.clear();
            self.b_to_a.clear();
        }

        fn send(
            now: Instant,
            sender: &mut Endpoint,
            packets: impl IntoIterator<Item = PacketMut>,
            out: &mut Vec<PacketMut>,
        ) {
            let id = PeerId(1);
            let mut acts = sender.send(now, HashMap::from([(id, packets.into_iter().collect())]));
            match acts.to_peers.len() {
                0 => (),
                1 => {
                    out.extend(acts.to_peers.remove(&id).unwrap());
                }
                _ => panic!(
                    "got packets for {} peers, expected 0 or 1",
                    acts.to_peers.len()
                ),
            }
        }

        fn recv(
            now: Instant,
            receiver: &mut Endpoint,
            packets: &mut Vec<PacketMut>,
            to_local: &mut Vec<PacketMut>,
            to_peer: &mut Vec<PacketMut>,
        ) {
            let id = PeerId(1);
            let mut acts = receiver.recv(now, std::mem::take(packets));
            match acts.to_peers.len() {
                0 => (),
                1 => to_peer.extend(acts.to_peers.remove(&id).unwrap()),
                _ => panic!(
                    "got packets for {} peers, expected 1 or 0",
                    acts.to_peers.len()
                ),
            }
            match acts.to_local.len() {
                0 => (),
                1 => to_local.extend(acts.to_local.remove(&id).unwrap()),
                _ => panic!(
                    "got packets from {} peers, expected 0 or 1",
                    acts.to_local.len()
                ),
            }
        }

        fn assert_packets<T: Into<PacketMatcher>>(
            packets: &[PacketMut],
            matchers: impl IntoIterator<Item = T>,
        ) {
            let matchers = matchers.into_iter();
            assert_eq!(packets.len(), matchers.size_hint().0);
            for (packet, matcher) in packets.iter().zip(matchers) {
                matcher.into().assert_matches(packet);
            }
        }

        fn events(now: Instant, ep: &mut Endpoint, to_peer: &mut Vec<PacketMut>) {
            let id = PeerId(1);
            let mut acts = ep.dispatch_events(now);
            match acts.to_peers.len() {
                0 => (),
                1 => to_peer.extend(acts.to_peers.remove(&id).unwrap()),
                _ => panic!(
                    "got packets for {} peers, expected 1 or 0",
                    acts.to_peers.len()
                ),
            }
        }

        /// Send cleartext packets from endpoint A to endpoint B.
        ///
        /// This may result in the queuing of encrypted packets from A to B, which can be
        /// inspected with [`EndpointPair::assert_a_to_b`].
        pub fn send_from_a(&mut self, now: Instant, packets: impl IntoIterator<Item = PacketMut>) {
            EndpointPair::send(now, &mut self.a, packets, &mut self.a_to_b);
        }

        /// Send cleartext packets from endpoint B to endpoint A.
        ///
        /// This may result in the queuing of encrypted packets from B to A, which can be
        /// inspected with [`EndpointPair::assert_b_to_a`].
        pub fn send_from_b(&mut self, now: Instant, packets: impl IntoIterator<Item = PacketMut>) {
            EndpointPair::send(now, &mut self.b, packets, &mut self.b_to_a);
        }

        /// Deliver all queued packets in transit from B to A.
        ///
        /// This may result in the queuing of encrypted packets from A to B, which can be inspected
        /// with [`EndpointPair::assert_a_to_b`], as well as locally delivered cleartext which can
        /// be inspected with [`EndpointPair::assert_recieved_at_a`].
        pub fn recv_at_a(&mut self, now: Instant) {
            EndpointPair::recv(
                now,
                &mut self.a,
                &mut self.b_to_a,
                &mut self.received_at_a,
                &mut self.a_to_b,
            );
        }

        /// Deliver all queued packets in transit from A to B.
        ///
        /// This may result in the queuing of encrypted packets from B to A, which can be inspected
        /// with [`EndpointPair::assert_b_to_a`], as well as locally delivered cleartext which can
        /// be inspected with [`EndpointPair::assert_recieved_at_b`].
        pub fn recv_at_b(&mut self, now: Instant) {
            EndpointPair::recv(
                now,
                &mut self.b,
                &mut self.a_to_b,
                &mut self.received_at_b,
                &mut self.b_to_a,
            );
        }

        /// Process pending events at A.
        ///
        /// This may result in the queuing of encrypted packets from A to B, which can be inspected
        /// with [`EndpointPair::assert_a_to_b`].
        pub fn event_a(&mut self, now: Instant) {
            EndpointPair::events(now, &mut self.a, &mut self.a_to_b);
        }

        /// Process pending events at B.
        ///
        /// This may result in the queuing of encrypted packets from B to A, which can be inspected
        /// with [`EndpointPair::assert_b_to_a`].
        pub fn event_b(&mut self, now: Instant) {
            EndpointPair::events(now, &mut self.b, &mut self.b_to_a);
        }

        /// Drop in-flight packets from A to B.
        pub fn drop_a_to_b(&mut self) {
            self.a_to_b.clear();
        }

        /// Drop in-flight packets from B to A.
        pub fn drop_b_to_a(&mut self) {
            self.b_to_a.clear();
        }

        /// Assert that packets currently in flight from A to B match the expected packet shapes.
        ///
        /// The inspection is non-destructive, in-flight packets will be delivered by the next call
        /// to [`EndpointPair::recv_at_b`].
        pub fn assert_a_to_b<T: Into<PacketMatcher>>(&self, packets: impl IntoIterator<Item = T>) {
            EndpointPair::assert_packets(&self.a_to_b, packets);
        }

        /// Assert that packets currently in flight from B to A match the expected packet shapes.
        ///
        /// The inspection is non-destructive, in-flight packets will be delivered by the next call
        /// to [`EndpointPair::recv_at_a`].
        pub fn assert_b_to_a<T: Into<PacketMatcher>>(&self, packets: impl IntoIterator<Item = T>) {
            EndpointPair::assert_packets(&self.b_to_a, packets);
        }

        /// Assert that data packets decrypted at A match the expected packet shapes.
        ///
        /// The receive queue is cleared upon inspection.
        pub fn assert_received_at_a<T: Into<PacketMatcher>>(
            &mut self,
            packets: impl IntoIterator<Item = T>,
        ) {
            EndpointPair::assert_packets(&self.received_at_a, packets);
            self.received_at_a.clear();
        }

        /// Assert that data packets decrypted at B match the expected packet shapes.
        ///
        /// The receive queue is cleared upon inspection.
        pub fn assert_received_at_b<T: Into<PacketMatcher>>(
            &mut self,
            packets: impl IntoIterator<Item = T>,
        ) {
            EndpointPair::assert_packets(&self.received_at_b, packets);
            self.received_at_b.clear();
        }
    }

    /// Assert that the given packet slice is empty.
    pub fn assert_no_packets(packets: &[PacketMut]) {
        assert_eq!(packets.len(), 0);
    }

    #[test]
    fn test_one_peer() {
        use PacketMatcher::*;

        let mut p = EndpointPair::new();
        let t = TestClock::new();

        // A sends to B. Results in a handshake initiation being transmitted, not the
        // requested packet (which gets buffered internally by the endpoint).
        p.send_from_a(t.at(0), [packet(1), packet(2)]);
        p.assert_a_to_b([HandshakeInitiation]);

        // A sends another packet. No activity on the wire.
        p.send_from_a(t.at(1), [packet(3)]);
        p.assert_a_to_b([HandshakeInitiation]);

        // B processes the handshake and responds. No packets delivered to B.
        p.recv_at_b(t.at(2));
        p.assert_b_to_a([HandshakeResponse]);
        assert_no_packets(&p.received_at_b);

        // A processes the response, and sends its queued packets.
        p.recv_at_a(t.at(3));
        p.assert_a_to_b([TransportData, TransportData, TransportData]);
        assert_no_packets(&p.received_at_a);

        // B receives
        p.recv_at_b(t.at(4));
        p.assert_received_at_b([packet(1), packet(2), packet(3)]);
        assert_no_packets(&p.b_to_a);

        // B sends
        p.send_from_b(t.at(5), [packet(4)]);
        p.assert_b_to_a([TransportData]);

        // A receives
        p.recv_at_a(t.at(6));
        p.assert_received_at_a([packet(4)]);
        assert_no_packets(&p.a_to_b);
    }

    #[test]
    fn test_rotation_initiator() {
        use PacketMatcher::*;

        let mut p = EndpointPair::new();
        let t = TestClock::new();

        // A sends a packet to establish a session.
        p.send_from_a(t.at(0), [packet(1)]);
        p.recv_at_b(t.at(1));
        p.recv_at_a(t.at(2));
        p.recv_at_b(t.at(3));
        assert_no_packets(&p.received_at_a);
        p.assert_received_at_b([packet(1)]);
        assert_no_packets(&p.a_to_b);
        assert_no_packets(&p.b_to_a);

        // After session becomes stale, A sends a packet, causing a new handshake.
        p.send_from_a(t.at(125), [packet(2)]);
        p.assert_a_to_b([TransportData, HandshakeInitiation]);
        // B receives packet and responds to handshake.
        p.recv_at_b(t.at(126));
        p.assert_received_at_b([packet(2)]);
        p.assert_b_to_a([HandshakeResponse]);
        // A receives handshake response, sends empty confirmation packet.
        p.recv_at_a(t.at(127));
        assert_no_packets(&p.received_at_a);
        p.assert_a_to_b([TransportData]);
        // B receives confirmation, finalizes rotation.
        p.recv_at_b(t.at(128));
        assert_no_packets(&p.received_at_b);
    }

    #[test]
    fn test_rotation_responder() {
        use PacketMatcher::*;

        let mut p = EndpointPair::new();
        let t = TestClock::new();

        // A sends a packet to establish a session.
        p.send_from_a(t.at(0), [packet(1)]);
        p.recv_at_b(t.at(1));
        p.recv_at_a(t.at(2));
        p.recv_at_b(t.at(3));
        assert_no_packets(&p.received_at_a);
        p.assert_received_at_b([packet(1)]);
        assert_no_packets(&p.a_to_b);
        assert_no_packets(&p.b_to_a);

        // After session becomes stale, B sends a packet.
        p.send_from_b(t.at(125), [packet(2)]);
        p.assert_b_to_a([TransportData]);
        // A receives packet, initiates handshake.
        p.recv_at_a(t.at(126));
        p.assert_received_at_a([packet(2)]);
        p.assert_a_to_b([HandshakeInitiation]);
        // B receives handshake init, sends response.
        p.recv_at_b(t.at(127));
        assert_no_packets(&p.received_at_b);
        p.assert_b_to_a([HandshakeResponse]);
        // A receives response, sends confirmation
        p.recv_at_a(t.at(128));
        assert_no_packets(&p.received_at_a);
        p.assert_a_to_b([TransportData]);
        // B receives confirmation, finalizes rotation.
        p.recv_at_b(t.at(129));
        assert_no_packets(&p.received_at_b);
    }

    #[test]
    fn test_handshake_timeout() {
        use PacketMatcher::*;

        let mut p = EndpointPair::new();
        let t = TestClock::new();

        // A sends to B. Triggers a handshake initiation, which is lost.
        p.send_from_a(t.at(0), [packet(1)]);
        p.assert_a_to_b([HandshakeInitiation]);
        p.drop_a_to_b();

        // Timeout fires repeatedly, A retries.
        let mut at = 0;
        let timeout = HANDSHAKE_RETRY_TIMEOUT.as_secs();
        let deadline = HANDSHAKE_FAILURE_TIMEOUT.as_secs();
        while at + timeout < deadline {
            at += timeout;
            p.event_a(t.at(at));
            p.assert_a_to_b([HandshakeInitiation]);
            p.drop_a_to_b();
        }

        // Timeout fires for the final time, A gives up.
        p.event_a(t.at(at + timeout));
        assert_no_packets(&p.a_to_b);

        // A explicitly sends to B again. Triggers a new handshake initiation, which completes
        // this time.
        p.send_from_a(t.at(at + 10), [packet(2)]);
        p.assert_a_to_b([HandshakeInitiation]);

        p.recv_at_b(t.at(at + 11));
        p.assert_b_to_a([HandshakeResponse]);
        assert_no_packets(&p.received_at_b);

        p.recv_at_a(t.at(at + 12));
        p.assert_a_to_b([TransportData]);
        assert_no_packets(&p.received_at_a);

        p.recv_at_b(t.at(at + 13));
        assert_no_packets(&p.b_to_a);
        // B never receives packet(1), it was dropped when the first handshake failed.
        p.assert_received_at_b([packet(2)]);
    }

    #[test]
    fn responder_timeout() {
        use PacketMatcher::*;

        let mut p = EndpointPair::new();
        let t = TestClock::new();

        // A initiates, B responds.
        p.send_from_a(t.at(0), [packet(1)]);
        p.assert_a_to_b([HandshakeInitiation]);
        p.recv_at_b(t.at(1));
        p.assert_b_to_a([HandshakeResponse]);
        p.drop_b_to_a();

        // A vanishes, never confirms the handshake.
        // After session timeout, B abandons handshake state.
        p.event_b(t.at(1 + SESSION_LIFETIME.as_secs() + 1));

        // B tries to send. Triggers a handshake initiation since there's no more handshake state.
        p.send_from_b(t.at(1 + SESSION_LIFETIME.as_secs() + 2), [packet(1)]);
        p.assert_b_to_a([HandshakeInitiation]);
    }

    #[test]
    fn responder_timeout_with_packets() {
        use PacketMatcher::*;

        let mut p = EndpointPair::new();
        let t = TestClock::new();

        // A initiates, B responds.
        p.send_from_a(t.at(0), [packet(1)]);
        p.assert_a_to_b([HandshakeInitiation]);
        p.recv_at_b(t.at(1));
        p.assert_b_to_a([HandshakeResponse]);
        p.drop_b_to_a();

        // A vanishes, never confirms the handshake.

        // B sends while handshake is still pending. Packet queued.
        p.send_from_b(t.at(2), [packet(2)]);
        assert_no_packets(&p.b_to_a);

        // Pending handshake expires.
        let expiry = 1 + SESSION_LIFETIME.as_secs();
        p.event_b(t.at(expiry + 1));
        assert_no_packets(&p.b_to_a);

        // Expire A's handshake, to get everything back into an idle state.
        p.event_a(t.at(expiry + 1));
        assert_no_packets(&p.a_to_b);

        // B sends again, becomes initiator for a full completed handshake.
        p.send_from_b(t.at(expiry + 2), [packet(3)]);
        p.recv_at_a(t.at(expiry + 3));
        p.recv_at_b(t.at(expiry + 4));
        p.assert_b_to_a([TransportData]);
        p.recv_at_a(t.at(expiry + 5));

        // Only the latest sent packet survives, packet(1) and packet(2) are lost.
        assert_no_packets(&p.received_at_b);
        p.assert_received_at_a([packet(3)]);
    }

    // ThinkTerm (handshake replay): an initiation sent again -- by anyone who saw it, from
    // anywhere -- is not answered, and leaves the session it would replace as it was.
    #[test]
    fn a_replayed_initiation_is_not_answered() {
        let clock = TestClock::new();
        let mut p = EndpointPair::new();

        p.send_from_a(clock.at(0), [packet(1)]);
        p.assert_a_to_b([PacketMatcher::HandshakeInitiation]);
        let captured = p.a_to_b.clone();
        p.recv_at_b(clock.at(0));
        p.recv_at_a(clock.at(0));
        p.recv_at_b(clock.at(0));
        p.assert_received_at_b([packet(1)]);

        // The same initiation, later and again: not answered.
        for later in [1, 2, 30] {
            p.a_to_b = captured.clone();
            p.recv_at_b(clock.at(later));
            assert_no_packets(&p.b_to_a);
        }

        // Both ways still go over the session the real handshake made.
        p.send_from_b(clock.at(31), [packet(2)]);
        p.assert_b_to_a([PacketMatcher::TransportData]);
        p.recv_at_a(clock.at(31));
        p.assert_received_at_a([packet(2)]);
        p.send_from_a(clock.at(31), [packet(3)]);
        p.recv_at_b(clock.at(31));
        p.assert_received_at_b([packet(3)]);
    }

    // ThinkTerm (handshake replay): restarting a peer forgets its sessions, as removing it
    // and adding it back does, but not the last initiation it took: one replayed after is
    // not answered, and the next packet starts a new handshake that goes through.
    #[test]
    fn a_restarted_peer_still_refuses_a_replayed_initiation() {
        let clock = TestClock::new();
        let mut p = EndpointPair::new();

        p.send_from_a(clock.at(0), [packet(1)]);
        let captured = p.a_to_b.clone();
        p.recv_at_b(clock.at(0));
        p.recv_at_a(clock.at(0));
        p.recv_at_b(clock.at(0));
        p.assert_received_at_b([packet(1)]);

        assert!(p.b.restart_peer(PeerId(1)));
        assert!(!p.b.restart_peer(PeerId(9)), "no such peer");

        p.a_to_b = captured;
        p.recv_at_b(clock.at(1));
        assert_no_packets(&p.b_to_a);

        // Its session gone, B's next packet asks for a new one, which A answers.
        p.send_from_b(clock.at(2), [packet(2)]);
        p.assert_b_to_a([PacketMatcher::HandshakeInitiation]);
        p.recv_at_a(clock.at(2));
        p.assert_a_to_b([PacketMatcher::HandshakeResponse]);
        p.recv_at_b(clock.at(2));
        p.recv_at_a(clock.at(2));
        p.assert_received_at_a([packet(2)]);
    }

    /// ThinkTerm (no answer): the handshake initiations among `packets`.
    fn initiations(packets: &[PacketMut]) -> usize {
        packets
            .iter()
            .filter(|packet| HandshakeInitiation::try_ref_from_bytes(packet.as_ref()).is_ok())
            .count()
    }

    /// ThinkTerm (no answer): a session B started -- so A, its responder, never rotates it by
    /// itself -- and then B made anew, which knows nothing of it.
    fn session_then_b_restarts(t: &TestClock) -> EndpointPair {
        let mut p = EndpointPair::new();
        p.send_from_b(t.at(0), [packet(1)]);
        p.recv_at_a(t.at(0));
        p.recv_at_b(t.at(0));
        p.recv_at_a(t.at(0));
        p.assert_received_at_a([packet(1)]);
        p.restart_b();
        p
    }

    // ThinkTerm (no answer): what the rule is for. Upstream's endpoint goes on sending into a
    // session its peer forgot -- the peer restarted, and drops what comes on it without a word --
    // until the session is rotated by its initiator (120 s) or, on the responder's side, until it
    // expires (180 s).
    #[test]
    fn without_the_rule_unanswered_data_waits_for_the_session_to_expire() {
        let t = TestClock::new();
        let mut p = session_then_b_restarts(&t);
        p.a.set_no_answer_handshake(false);
        for s in 1..=SESSION_LIFETIME.as_secs() {
            p.send_from_a(t.at(s), [packet(2)]);
            p.event_a(t.at(s));
            assert_eq!(initiations(&p.a_to_b), 0, "at {s}s");
            p.drop_a_to_b();
        }
        // Only with the session gone does data ask for a new one.
        let expired = t.at(SESSION_LIFETIME.as_secs() + 6);
        p.event_a(expired);
        p.drop_a_to_b();
        p.send_from_a(expired, [packet(2)]);
        p.assert_a_to_b([PacketMatcher::HandshakeInitiation]);
    }

    // ThinkTerm (no answer): with it, data sent there and nothing back for NO_ANSWER_TIMEOUT
    // starts a new handshake; the peer answers it, and data goes through again.
    #[test]
    fn data_left_unanswered_starts_a_new_handshake() {
        use PacketMatcher::*;
        let t = TestClock::new();
        let mut p = session_then_b_restarts(&t);
        let sent = 1_000;
        p.send_from_a(t.at_ms(sent), [packet(2)]);
        p.assert_a_to_b([TransportData]);
        // B, made anew, takes none of it and says nothing.
        p.recv_at_b(t.at_ms(sent));
        assert_no_packets(&p.b_to_a);
        assert_no_packets(&p.received_at_b);

        // Not before the time is up: what A sends till then is a keepalive at most.
        let due = sent + NO_ANSWER_TIMEOUT.as_millis() as u64;
        p.event_a(t.at_ms(due - 100));
        assert_eq!(initiations(&p.a_to_b), 0);
        p.drop_a_to_b();
        p.event_a(t.at_ms(due + NO_ANSWER_SLACK.as_millis() as u64));
        p.assert_a_to_b([HandshakeInitiation]);

        // B answers it, and data goes through on the session that makes.
        let at = t.at_ms(due + 1_000);
        p.recv_at_b(at);
        p.assert_b_to_a([HandshakeResponse]);
        p.recv_at_a(at);
        p.assert_a_to_b([TransportData]);
        p.recv_at_b(at);
        p.send_from_a(at, [packet(3)]);
        p.recv_at_b(at);
        p.assert_received_at_b([packet(3)]);
    }

    // ThinkTerm (no answer): a peer that is there but has nothing to send answers data with
    // keepalives, sooner than the rule's time: data going one way starts no handshake.
    #[test]
    fn one_way_data_answered_by_keepalives_starts_no_handshake() {
        let t = TestClock::new();
        let mut p = EndpointPair::new();
        p.send_from_a(t.at(0), [packet(1)]);
        p.recv_at_b(t.at(0));
        p.recv_at_a(t.at(0));
        p.recv_at_b(t.at(0));
        // Short of the 120 s after which A, the initiator, rotates the session anyway.
        for s in 1..=100 {
            let now = t.at(s);
            p.send_from_a(now, [packet(2)]);
            p.event_a(now);
            p.event_b(now);
            assert_eq!(initiations(&p.a_to_b), 0, "A at {s}s");
            assert_eq!(initiations(&p.b_to_a), 0, "B at {s}s");
            p.recv_at_b(now);
            p.recv_at_a(now);
        }
    }

    // ThinkTerm (no answer): an idle session -- keepalives at most, either way -- starts no
    // handshake; nor does one whose peer went while nothing was sent to it.
    #[test]
    fn an_idle_session_starts_no_handshake() {
        let t = TestClock::new();
        let mut p = EndpointPair::new();
        p.send_from_a(t.at(0), [packet(1)]);
        p.recv_at_b(t.at(0));
        p.recv_at_a(t.at(0));
        p.recv_at_b(t.at(0));
        for s in 1..=100 {
            p.event_a(t.at(s));
            p.event_b(t.at(s));
            assert_eq!(
                initiations(&p.a_to_b) + initiations(&p.b_to_a),
                0,
                "at {s}s"
            );
            p.recv_at_b(t.at(s));
            p.recv_at_a(t.at(s));
        }
        p.restart_b();
        for s in 101..=400 {
            p.event_a(t.at(s));
            assert_eq!(initiations(&p.a_to_b), 0, "at {s}s");
            p.drop_a_to_b();
        }
    }

    // ThinkTerm (no answer): keepalives -- empty packets, as a persistent keepalive sends -- wait
    // for no answer.
    #[test]
    fn keepalives_alone_start_no_handshake() {
        let t = TestClock::new();
        let mut p = session_then_b_restarts(&t);
        for s in 1..SESSION_LIFETIME.as_secs() {
            p.send_from_a(t.at(s), [PacketMut::new(0)]);
            p.event_a(t.at(s));
            assert_eq!(initiations(&p.a_to_b), 0, "at {s}s");
            p.drop_a_to_b();
        }
    }

    // ThinkTerm (no answer): a peer gone for good, with data going to it all along: the first
    // new handshake goes NO_ANSWER_TIMEOUT after the first data, the next ones no faster than a
    // handshake retries -- never a storm -- and none once data has stopped and the last
    // handshake has given up.
    #[test]
    fn a_peer_gone_for_good_is_asked_no_faster_than_a_handshake_retries() {
        let t = TestClock::new();
        let mut p = session_then_b_restarts(&t);
        let mut asked = vec![];
        let first_data = 1_000;
        let last_data = 250_000;
        for ms in (first_data..=last_data).step_by(100) {
            let now = t.at_ms(ms);
            p.send_from_a(now, [packet(2)]);
            p.event_a(now);
            asked.extend(std::iter::repeat_n(ms, initiations(&p.a_to_b)));
            p.drop_a_to_b();
        }
        let due = first_data + NO_ANSWER_TIMEOUT.as_millis() as u64;
        assert!(
            (due..=due + NO_ANSWER_SLACK.as_millis() as u64).contains(&asked[0]),
            "{asked:?}"
        );
        let retry = HANDSHAKE_RETRY_TIMEOUT.as_millis() as u64;
        let closest = asked.windows(2).map(|w| w[1] - w[0]).min().unwrap();
        assert!(closest >= retry - 500, "{asked:?}");
        assert!(asked.len() as u64 <= (last_data - asked[0]) / (retry - 500) + 1);

        // Data stopped: the last rule's check and the handshake it may start run out.
        let quiet = last_data
            + (NO_ANSWER_TIMEOUT + NO_ANSWER_SLACK + HANDSHAKE_FAILURE_TIMEOUT).as_millis() as u64
            + 1_000;
        for ms in (last_data + 100..=quiet + 300_000).step_by(100) {
            p.event_a(t.at_ms(ms));
            if ms > quiet {
                assert_eq!(initiations(&p.a_to_b), 0, "at {ms}ms");
            }
            p.drop_a_to_b();
        }
    }

    // ThinkTerm (no answer): turned off, the rule never runs, and the session's own timers are
    // as upstream's (see without_the_rule_unanswered_data_waits_for_the_session_to_expire);
    // turned off while a check is due, that check goes too.
    #[test]
    fn turned_off_while_due_the_check_goes() {
        let t = TestClock::new();
        let mut p = session_then_b_restarts(&t);
        p.send_from_a(t.at(1), [packet(2)]);
        p.a.set_no_answer_handshake(false);
        for s in 2..60 {
            p.event_a(t.at(s));
            assert_eq!(initiations(&p.a_to_b), 0, "at {s}s");
            p.drop_a_to_b();
        }
    }
}
