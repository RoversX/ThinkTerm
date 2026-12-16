//! The tailnet's dataplane: packets between the overlay and the underlay.
// ThinkTerm (build): was `#![doc = include_str!("../README.md")]`; the README is not vendored.

extern crate ts_disco_protocol as disco;

use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

use ts_bart::RoutingTable;
use ts_packet::PacketMut;
use ts_packetfilter::{FilterExt, IpProto};
use ts_time::{Handle, Scheduler, TimeRange};
use ts_transport::PeerId;
use ts_tunnel::{Endpoint, NodeKeyPair};

pub mod async_tokio;
pub mod overlay_router;
mod packet_ident;
mod tcp_pins;
// ThinkTerm (udp replies)
mod udp_flows;
pub mod underlay_router;

pub use packet_ident::{PacketIdent, PacketType};

/// Duration without traffic after which to remove a peer from the active map.
const PEER_EXPIRATION: Duration = Duration::from_secs(45);

/// A data plane subsystem that can be the subject of timer events.
pub enum Subsystem {
    /// The wireguard component.
    Wireguard,

    /// Peer activity garbage collection.
    PeerGc,
}

/// Transforms packets to make tailscale happen.
pub struct DataPlane {
    tcp_pins: tcp_pins::TcpPins,
    // ThinkTerm (udp replies)
    udp_flows: udp_flows::UdpFlows,
    /// Wireguard encryption/decryption.
    pub wireguard: Endpoint,

    /// Outbound overlay router.
    pub or_out: overlay_router::outbound::Router,
    /// Outbound underlay router.
    pub ur_out: underlay_router::outbound::Router,

    /// Inbound source filter.
    src_filter_in: Arc<ts_bart::Table<PeerId>>,
    /// Inbound overlay router.
    pub or_in: overlay_router::inbound::Router,

    /// The packet filter.
    packet_filter: Arc<dyn ts_packetfilter::Filter + Send + Sync>,

    /// Per-peer timestamps of last outgoing data packets.
    ///
    /// Used to determine whether we should be running path discovery for this peer.
    pub active_peers: HashMap<PeerId, Instant>,

    /// Events queued for future processing.
    pub events: Scheduler<Subsystem>,

    /// Next event for the wireguard subsystem.
    pub wg_next: Option<Handle<Subsystem>>,

    /// Next event for the peer gc subsystem.
    pub peer_gc_next: Option<Handle<Subsystem>>,
}

impl DataPlane {
    /// Creates a new data plane for a wireguard node key.
    pub fn new(my_key: NodeKeyPair) -> Self {
        DataPlane {
            tcp_pins: Default::default(),
            udp_flows: Default::default(),
            wireguard: Endpoint::new(my_key),
            or_out: Default::default(),
            ur_out: Default::default(),
            src_filter_in: Default::default(),
            or_in: Default::default(),
            events: Default::default(),
            packet_filter: Arc::new(ts_packetfilter::DropAllFilter),
            active_peers: Default::default(),
            wg_next: None,
            peer_gc_next: None,
        }
    }

    /// ThinkTerm (udp replies): after a policy change only a fresh send
    /// from a live client socket can authorize replies under the new rules.
    pub fn set_packet_filter(&mut self, filter: Arc<dyn ts_packetfilter::Filter + Send + Sync>) {
        self.udp_flows.invalidate();
        self.packet_filter = filter;
    }

    /// ThinkTerm (udp replies): peer status updates rebuild this table
    /// even if none of the addresses in use changed hands.
    pub fn set_source_filter(&mut self, filter: Arc<ts_bart::Table<PeerId>>) {
        self.udp_flows.retain_sources(&filter);
        self.src_filter_in = filter;
    }

    /// A tracker restart may reuse numeric peer IDs. Retire the old crypto
    /// state (including queued plaintext) before installing any replacements.
    pub fn retain_tcp_peers(
        &mut self,
        mut keep: impl FnMut(PeerId, &str, Option<ts_tunnel::NodePublicKey>) -> bool,
    ) {
        self.tcp_pins.owners.retain(|id, owner| {
            let id_wg = ts_tunnel::PeerId(id.0);
            if keep(*id, &owner.stable_id, self.wireguard.peer_key(id_wg)) {
                return true;
            }
            self.udp_flows.forget_peer(*id);
            self.wireguard.remove_peer(id_wg);
            false
        });
    }

    /// ThinkTerm (peer pins): the stable ID and device addresses `peer`
    /// answers for, which pinned TCP flows are matched against.
    pub fn set_tcp_peer(
        &mut self,
        peer: PeerId,
        stable_id: String,
        addresses: [std::net::IpAddr; 2],
    ) {
        if self
            .tcp_pins
            .owners
            .get(&peer)
            .is_some_and(|old| old.stable_id != stable_id || old.addresses != addresses)
        {
            self.udp_flows.forget_peer(peer);
        }
        self.tcp_pins.owners.insert(
            peer,
            tcp_pins::Owner {
                stable_id,
                addresses,
            },
        );
    }

    /// Pad `packets` to a 16-byte boundary, as required by `ts_tunnel`.
    fn pad_packets(packets: &mut Vec<PacketMut>) {
        const PAD_ALIGN: usize = 16;
        for p in packets {
            let m = p.len() % PAD_ALIGN;
            if m != 0 {
                p.grow_back(PAD_ALIGN - m);
            }
        }
    }

    /// Remove padding from `packets`.
    ///
    /// Packets which do not superficially match the structure of an IPv4 or IPv6 packet are
    /// removed from `packets`.
    fn unpad_packets(packets: &mut Vec<PacketMut>) {
        packets.retain_mut(|packet| {
            if let Some(sz) = packet.get_ip_len() {
                packet.resize(sz);
                true
            } else {
                false
            }
        });
    }

    /// Processes packets originating from the local device.
    #[tracing::instrument(skip_all, fields(n_packets = packets.len()))]
    pub fn process_outbound(&mut self, packets: Vec<PacketMut>) -> OutboundResult {
        let overlay_router::outbound::Result {
            to_wireguard,
            mut loopback,
        } = self.or_out.route(packets);
        loopback.retain(|_, batch| {
            batch.retain(|packet| self.tcp_pins.allows(packet, None, true));
            !batch.is_empty()
        });

        let now = Instant::now();

        let to_wireguard = to_wireguard
            .into_iter()
            .filter_map(|(id, mut packets)| {
                packets.retain(|packet| self.tcp_pins.allows(packet, Some(id), true));
                if packets.is_empty() {
                    return None;
                }
                // ThinkTerm (udp replies)
                for packet in &packets {
                    self.udp_flows.note_sent(packet.as_ref(), id, now);
                }
                self.active_peers.insert(id, now);
                Self::pad_packets(&mut packets);
                Some((ts_tunnel::PeerId(id.0), packets))
            })
            .collect::<Vec<_>>();

        let ts_tunnel::SendResult {
            to_peers: encrypted,
        } = self.wireguard.send(Instant::now(), to_wireguard);

        let to_peers = self
            .ur_out
            .route(encrypted.into_iter().map(|(k, v)| (PeerId(k.0), v)));

        self.ensure_events(now);

        OutboundResult { to_peers, loopback }
    }

    /// Processes packets received from elsewhere.
    pub fn process_inbound(
        &mut self,
        packets: impl IntoIterator<Item = PacketMut>,
    ) -> InboundResult {
        let (wireguard, disco, stun) = packets.into_iter().fold(
            (vec![], vec![], vec![]),
            |(mut wg, mut disco, mut stun), pkt| {
                let ident = PacketIdent::identify(pkt.as_ref());

                match ident.ty {
                    PacketType::Disco => {
                        disco.push(pkt);
                    }
                    PacketType::StunBinding => {
                        stun.push(pkt);
                    }
                    PacketType::Wireguard | PacketType::Unknown => wg.push(pkt),
                }

                (wg, disco, stun)
            },
        );

        let ts_tunnel::RecvResult { to_local, to_peers } =
            self.wireguard.recv(Instant::now(), wireguard);

        let now = Instant::now();
        let to_local = to_local
            .into_iter()
            .filter_map(
                |(peer_id, mut packets)| -> Option<(ts_tunnel::PeerId, Vec<PacketMut>)> {
                    Self::unpad_packets(&mut packets);
                    if packets.is_empty() {
                        None
                    } else {
                        Some((peer_id, packets))
                    }
                },
            )
            .map(|(peer_id, mut packets)| {
                let _span = tracing::trace_span!(
                    "src_filter_inbound",
                    peer_id = ?peer_id,
                    n_packet = packets.len(),
                )
                .entered();

                packets.retain(|packet| {
                    let Some(src) = packet.get_src_addr() else {
                        tracing::trace!("does not look like ip packet");
                        return false;
                    };
                    let verdict = if let Some(allowed_peer) = self.src_filter_in.lookup(src) {
                        *allowed_peer == PeerId(peer_id.0)
                    } else {
                        tracing::trace!(remote_ip = %src, "unknown peer address");
                        false
                    };
                    tracing::trace!(?src, verdict);
                    verdict && self.tcp_pins.allows(packet, Some(PeerId(peer_id.0)), false)
                });

                (PeerId(peer_id.0), packets)
            })
            .map(|(peer, mut v)| {
                let _span =
                    tracing::trace_span!("packet_filter_inbound", n_packet = v.len()).entered();

                v.retain(|pkt| {
                    inbound_allowed(pkt.as_ref(), self.packet_filter.as_ref())
                        // ThinkTerm (udp replies)
                        || self.udp_flows.answers(pkt.as_ref(), peer, now)
                });

                v
            });

        let to_peers = to_peers
            .into_iter()
            .map(|(k, v)| (ts_transport::PeerId(k.0), v))
            .inspect(|(id, _)| {
                self.active_peers.insert(*id, now);
            });

        let to_local = self.or_in.route(to_local.flatten());
        let to_peers = self.ur_out.route(to_peers);

        self.ensure_events(now);

        InboundResult {
            to_local,
            to_peers,
            disco,
            stun,
        }
    }

    /// Return the next time at which [`DataPlane::process_events`] must be called.
    ///
    /// [`DataPlane::process_outbound`], [`DataPlane::process_inbound`] and
    /// [`DataPlane::process_events`] may all update the next event time. Callers should prefer
    /// calling `next_event` as needed to get a correct result, rather than store the returned
    /// value.
    pub fn next_event(&self) -> Option<Instant> {
        self.events.next_dispatch()
    }

    /// Process all queued events that are due for processing.
    ///
    /// Must be called at least as often as dictated by [`DataPlane::next_event`] for the
    /// data plane to function correctly. It is harmless to call it more frequently.
    pub fn process_events(&mut self) -> underlay_router::outbound::Result {
        let mut to_peers = HashMap::new();
        let now = Instant::now();
        let mut should_gc = false;

        for event in self.events.dispatch(now) {
            match event {
                Subsystem::Wireguard => {
                    let res = self.wireguard.dispatch_events(now);
                    to_peers.extend(
                        res.to_peers
                            .into_iter()
                            .map(|(id, pkts)| (ts_transport::PeerId(id.0), pkts))
                            .inspect(|(id, _)| {
                                self.active_peers.insert(*id, now);
                            }),
                    );
                }
                Subsystem::PeerGc => should_gc = true,
            }
        }

        if should_gc {
            let _span =
                tracing::trace_span!("peer gc", n_active_peers_pre = self.active_peers.len())
                    .entered();

            self.active_peers.retain(|id, &mut last_traffic| {
                let elapsed = now - last_traffic;
                let keep = elapsed < PEER_EXPIRATION;

                if !keep {
                    tracing::trace!(peer_id = %id, ?elapsed, "peer expired");
                }

                keep
            });

            tracing::trace!(n_active_peers_post = self.active_peers.len());

            // remove so ensure_peer_gc sees there's no pending event and reschedules it
            self.peer_gc_next = None;
        }

        let to_peers = self.ur_out.route(to_peers);
        self.ensure_events(now);

        to_peers
    }

    fn ensure_events(&mut self, now: Instant) {
        self.ensure_wg();
        self.ensure_peer_gc(now);
    }

    fn ensure_wg(&mut self) {
        self.wg_next = self
            .wireguard
            .next_event()
            .map(|tr| self.events.add(tr, Subsystem::Wireguard));
    }

    fn ensure_peer_gc(&mut self, now: Instant) {
        if self.active_peers.is_empty() {
            self.peer_gc_next = None;
        } else if self.peer_gc_next.is_none() {
            self.peer_gc_next = Some(self.events.add(
                TimeRange::new_around(now + Duration::from_secs(10), Duration::from_millis(2500)),
                Subsystem::PeerGc,
            ));
        }
    }
}

/// The result of processing outbound packets.
pub struct OutboundResult {
    /// Packets to be sent into underlay transports for transmission.
    pub to_peers: underlay_router::outbound::Result,

    /// Packets to be looped back and delivered to overlay transports.
    pub loopback: overlay_router::inbound::Result,
}

/// The result of processing inbound packets.
pub struct InboundResult {
    /// Decrypted packets to be delivered to overlay transports.
    pub to_local: overlay_router::inbound::Result,
    /// Encrypted packets to be sent to wireguard peers by the underlay.
    pub to_peers: underlay_router::outbound::Result,

    /// Encrypted disco packets to be handled externally.
    pub disco: Vec<PacketMut>,

    /// STUN packets to be handled externally.
    pub stun: Vec<PacketMut>,
}

/// Whether a packet come in from a peer, past the check that its source is that peer's, may go
/// on to the node: the access rules' to say, but for what answers the node's own connections.
fn inbound_allowed(
    pkt: &[u8],
    packet_filter: &(dyn ts_packetfilter::Filter + Send + Sync),
) -> bool {
    let Ok(pkt) = etherparse::SlicedPacket::from_ip(pkt) else {
        tracing::trace!("does not look like ip packet");
        return false;
    };

    // ThinkTerm (return traffic): as tailscaled's filter has it ("tcp non-syn" in its runIn4
    // and runIn6), a TCP segment that is not a bare SYN carries on a connection, which no one
    // can open without one, and goes in whatever the rules say: they are for connections made
    // to the node. Upstream held every packet to them by its destination port, so the SYN-ACK
    // answering the node's own connection, to its ephemeral port, was dropped wherever the
    // rules let no peer reach the node, and the node could connect nowhere.
    if let Some(etherparse::TransportSlice::Tcp(tcp)) = &pkt.transport
        && (!tcp.syn() || tcp.ack())
    {
        tracing::trace!("tcp non-syn");
        return true;
    }

    let (proto, src, dst) = match pkt.net {
        Some(etherparse::NetSlice::Ipv4(ipv4)) => (
            IpProto::new(ipv4.payload().ip_number.0 as _),
            ipv4.header().source_addr().into(),
            ipv4.header().destination_addr().into(),
        ),
        Some(etherparse::NetSlice::Ipv6(ipv6)) => (
            IpProto::new(ipv6.payload().ip_number.0 as _),
            ipv6.header().source_addr().into(),
            ipv6.header().destination_addr().into(),
        ),
        _ => {
            unreachable!("unexpected packet kind");
        }
    };

    let (_src_port, dst_port) = match pkt.transport {
        Some(etherparse::TransportSlice::Udp(udp)) => (udp.source_port(), udp.destination_port()),
        Some(etherparse::TransportSlice::Tcp(tcp)) => (tcp.source_port(), tcp.destination_port()),
        _ => (0, 0),
    };

    let info = ts_packetfilter::PacketInfo {
        ip_proto: proto,
        port: dst_port,
        src,
        dst,
    };

    // TODO(npry): wire in nodecaps
    let caps = [];
    let verdict = packet_filter.can_access(&info, caps);

    tracing::trace!(?info, ?caps, verdict);

    verdict
}

// ThinkTerm (return traffic)
#[cfg(test)]
mod return_traffic_tests {
    use super::*;

    fn tcp(syn: bool, ack: bool) -> Vec<u8> {
        let builder = etherparse::PacketBuilder::ipv4([100, 64, 0, 2], [100, 64, 0, 1], 64)
            .tcp(22, 50000, 1, 64000);
        let builder = if syn { builder.syn() } else { builder };
        let builder = if ack { builder.ack(1) } else { builder };
        let mut packet = vec![];
        builder.write(&mut packet, &[]).unwrap();
        packet
    }

    #[test]
    fn answers_to_the_nodes_own_connections_come_in_whatever_the_rules() {
        let none = ts_packetfilter::DropAllFilter;
        assert!(inbound_allowed(&tcp(true, true), &none), "a SYN-ACK");
        assert!(inbound_allowed(&tcp(false, true), &none), "an ACK");
        assert!(
            inbound_allowed(&tcp(false, false), &none),
            "a RST or FIN, say"
        );
        assert!(
            !inbound_allowed(&tcp(true, false), &none),
            "a new connection is the rules' to let in"
        );
        let mut udp = vec![];
        etherparse::PacketBuilder::ipv4([100, 64, 0, 2], [100, 64, 0, 1], 64)
            .udp(53, 50000)
            .write(&mut udp, &[])
            .unwrap();
        assert!(!inbound_allowed(&udp, &none), "anything else, the rules'");
        assert!(!inbound_allowed(b"not a packet", &none));
    }
}
