//! ThinkTerm (udp replies): only a live outbound socket can establish
//! return traffic. A listener sending a response must never acquire a
//! second way around the incoming packet filter.
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::Weak,
    time::{Duration, Instant},
};
use ts_transport::PeerId;

const MOST: usize = 512;
// A quiet QUIC connection sends keepalives within this interval. Inbound
// traffic alone cannot extend the lifetime of a reply permission.
const REPLY_LIFETIME: Duration = Duration::from_secs(30);

type Flow = (SocketAddr, SocketAddr);

struct Client {
    // The socket is the sole strong owner, including while being handed
    // back to its caller. A close takes effect even before the next event.
    live: Weak<()>,
    peer: Option<PeerId>,
}

#[derive(Default)]
pub(crate) struct UdpFlows {
    // One registration per outbound socket, and at most MOST recent sends.
    clients: HashMap<Flow, Client>,
    replies: HashMap<Flow, Instant>,
}

impl UdpFlows {
    pub(crate) fn bind(&mut self, local: SocketAddr, remote: SocketAddr, live: Weak<()>) {
        self.clients.retain(|_, c| c.live.strong_count() != 0);
        self.replies
            .retain(|flow, _| self.clients.contains_key(flow));
        let flow = (local, remote);
        // A new socket at the same tuple must send before it can get replies.
        self.replies.remove(&flow);
        self.clients.insert(flow, Client { live, peer: None });
    }

    pub(crate) fn invalidate(&mut self) {
        self.replies.clear();
    }

    /// Preserve the original send time only while the source address
    /// still resolves to the authenticated peer the packet went to.
    pub(crate) fn retain_sources(&mut self, sources: &ts_bart::Table<PeerId>) {
        use ts_bart::RoutingTable;
        self.replies.retain(|flow, _| {
            self.clients.get(flow).is_some_and(|client| {
                client.live.strong_count() != 0
                    && client
                        .peer
                        .is_some_and(|peer| sources.lookup(flow.1.ip()) == Some(&peer))
            })
        });
    }

    pub(crate) fn forget_peer(&mut self, peer: PeerId) {
        self.clients.retain(|_, c| c.peer != Some(peer));
        self.replies
            .retain(|flow, _| self.clients.contains_key(flow));
    }

    pub(crate) fn note_sent(&mut self, packet: &[u8], peer: PeerId, now: Instant) {
        if self.clients.is_empty() || !looks_udp(packet) {
            return;
        }
        let Some(flow) = udp_ends(packet) else { return };
        let Some(client) = self.clients.get_mut(&flow) else {
            return;
        };
        if client.live.strong_count() == 0 || *client.peer.get_or_insert(peer) != peer {
            return;
        }
        if self.replies.len() >= MOST && !self.replies.contains_key(&flow) {
            let oldest = self
                .replies
                .iter()
                .min_by_key(|(_, at)| **at)
                .map(|(flow, _)| *flow);
            if let Some(oldest) = oldest {
                self.replies.remove(&oldest);
            }
        }
        self.replies.insert(flow, now);
    }

    pub(crate) fn answers(&self, packet: &[u8], peer: PeerId, now: Instant) -> bool {
        if self.replies.is_empty() || !looks_udp(packet) {
            return false;
        }
        let Some((remote, local)) = udp_ends(packet) else {
            return false;
        };
        let flow = (local, remote);
        self.replies
            .get(&flow)
            .is_some_and(|sent| now.saturating_duration_since(*sent) < REPLY_LIFETIME)
            && self
                .clients
                .get(&flow)
                .is_some_and(|client| client.peer == Some(peer) && client.live.strong_count() != 0)
    }
}

/// Whether `packet` is IPv4 or IPv6 carrying UDP straight after its header.
fn looks_udp(packet: &[u8]) -> bool {
    const UDP: u8 = 17;
    match packet.first().map(|first| first >> 4) {
        Some(4) => packet.get(9) == Some(&UDP),
        Some(6) => packet.get(6) == Some(&UDP),
        _ => false,
    }
}

/// The source and destination of a UDP packet.
fn udp_ends(packet: &[u8]) -> Option<(SocketAddr, SocketAddr)> {
    let sliced = etherparse::SlicedPacket::from_ip(packet).ok()?;
    let Some(etherparse::TransportSlice::Udp(udp)) = &sliced.transport else {
        return None;
    };
    let (from, to): (IpAddr, IpAddr) = match &sliced.net {
        Some(etherparse::NetSlice::Ipv4(ipv4)) => (
            ipv4.header().source_addr().into(),
            ipv4.header().destination_addr().into(),
        ),
        Some(etherparse::NetSlice::Ipv6(ipv6)) => (
            ipv6.header().source_addr().into(),
            ipv6.header().destination_addr().into(),
        ),
        _ => return None,
    };
    Some((
        SocketAddr::new(from, udp.source_port()),
        SocketAddr::new(to, udp.destination_port()),
    ))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Arc;

    /// A UDP packet from `from` to `to`.
    pub(crate) fn udp(from: SocketAddr, to: SocketAddr) -> Vec<u8> {
        let builder = match (from.ip(), to.ip()) {
            (IpAddr::V4(a), IpAddr::V4(b)) => {
                etherparse::PacketBuilder::ipv4(a.octets(), b.octets(), 64)
            }
            (IpAddr::V6(a), IpAddr::V6(b)) => {
                etherparse::PacketBuilder::ipv6(a.octets(), b.octets(), 64)
            }
            _ => unreachable!("one family"),
        };
        let mut packet = vec![];
        builder
            .udp(from.port(), to.port())
            .write(&mut packet, b"quic")
            .unwrap();
        packet
    }

    fn at(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    const PEER: PeerId = PeerId(7);

    #[test]
    fn a_server_reply_never_grants_an_inbound_exception() {
        let mut flows = UdpFlows::default();
        let listener = at("100.64.0.1:60000");
        let client = at("100.64.0.2:54321");
        let now = Instant::now();
        let live = Arc::new(());
        // There may be another, outgoing connection on the same node.
        flows.bind(at("100.64.0.1:60001"), client, Arc::downgrade(&live));
        flows.note_sent(&udp(listener, client), PEER, now);
        assert!(!flows.answers(&udp(client, listener), PEER, now));
    }

    #[test]
    fn revoking_listener_access_stops_an_active_exchange() {
        use crate::{
            DataPlane,
            overlay_router::{inbound, outbound},
        };
        use ts_bart::{RoutingTable, Table};
        use ts_tunnel::{NodeKeyPair, NodePublicKey};

        struct AllowListener;
        impl ts_packetfilter::Filter for AllowListener {
            fn match_for(
                &self,
                info: &ts_packetfilter::PacketInfo,
                _: ts_packetfilter::filter::CapIter<'_, '_>,
            ) -> Option<&str> {
                (info.port == 60000).then_some("listener")
            }
        }

        fn plane(keys: NodeKeyPair, peer_key: NodePublicKey, peer: SocketAddr) -> DataPlane {
            let mut dp = DataPlane::new(keys);
            dp.wireguard.upsert_peer(ts_tunnel::PeerConfig::new(
                ts_tunnel::PeerId(PEER.0),
                peer_key,
                [0; 32],
            ));
            dp.ur_out
                .table
                .insert(PEER, (1.into(), ts_transport::DynEndpoint::derp(peer_key)));
            let route = format!("{}/32", peer.ip()).parse().unwrap();
            let mut sources = Table::default();
            sources.insert(route, PEER);
            dp.set_source_filter(Arc::new(sources));
            let mut out = Table::default();
            out.insert(route, outbound::RouteAction::Wireguard(PEER));
            dp.or_out.swap(out);
            let mut input = Table::default();
            input.insert(
                "100.64.0.0/10".parse().unwrap(),
                inbound::RouteAction::ToOverlay(1.into()),
            );
            dp.or_in.swap(input);
            dp
        }

        // Exercise both routers and the authenticated peer check. The first
        // datagram also needs a WireGuard handshake before it can arrive.
        fn delivered(from: &mut DataPlane, to: &mut DataPlane, packet: Vec<u8>) -> bool {
            let mut flight = from.process_outbound(vec![packet.into()]).to_peers;
            for _ in 0..3 {
                assert!(!flight.is_empty(), "expected a packet on the wire");
                let received = to.process_inbound(flight.into_values().flatten());
                if received.to_peers.is_empty() || !received.to_local.is_empty() {
                    return !received.to_local.is_empty();
                }
                flight = from
                    .process_inbound(received.to_peers.into_values().flatten())
                    .to_peers;
            }
            panic!("handshake did not complete");
        }

        let local = at("100.64.0.1:51234");
        let remote = at("100.64.0.2:60000");
        let (a, b) = (NodeKeyPair::random(), NodeKeyPair::random());
        let key = a.public;
        let mut client = plane(a, b.public, remote);
        let mut server = plane(b, key, local);
        let live = Arc::new(());
        client.udp_flows.bind(local, remote, Arc::downgrade(&live));
        server.set_packet_filter(Arc::new(AllowListener));
        assert!(delivered(&mut client, &mut server, udp(local, remote)));
        assert!(delivered(&mut server, &mut client, udp(remote, local)));
        server.set_packet_filter(Arc::new(ts_packetfilter::DropAllFilter));
        assert!(!delivered(&mut client, &mut server, udp(local, remote)));
        // A listener can still send a delayed reply or a keepalive. It
        // must not reopen the revoked route back to the listener.
        assert!(delivered(&mut server, &mut client, udp(remote, local)));
        assert!(!delivered(&mut client, &mut server, udp(local, remote)));
        server.set_packet_filter(Arc::new(AllowListener));
        assert!(delivered(&mut client, &mut server, udp(local, remote)));
        drop(live);
        assert!(!delivered(&mut server, &mut client, udp(remote, local)));
    }

    #[test]
    fn only_the_answer_to_what_went_out_comes_back() {
        let now = Instant::now();
        for (node, server) in [
            (at("100.64.0.1:51234"), at("100.64.0.2:60000")),
            (
                at("[fd7a:115c:a1e0::1]:51234"),
                at("[fd7a:115c:a1e0::2]:60000"),
            ),
        ] {
            let mut flows = UdpFlows::default();
            let live = Arc::new(());
            flows.bind(node, server, Arc::downgrade(&live));
            let reply = udp(server, node);
            assert!(!flows.answers(&reply, PEER, now), "nothing went out yet");
            flows.note_sent(&udp(node, server), PEER, now);
            assert!(flows.answers(&reply, PEER, now));
            assert!(!flows.answers(&reply, PeerId(8), now));
            assert!(!flows.answers(&udp(SocketAddr::new(server.ip(), 60001), node), PEER, now));
            assert!(!flows.answers(&udp(server, SocketAddr::new(node.ip(), 51235)), PEER, now));
            assert!(!flows.answers(&udp(node, server), PEER, now));
            assert!(!flows.answers(b"not a packet", PEER, now));
            // An inbound packet never refreshes the permission.
            assert!(!flows.answers(&reply, PEER, now + REPLY_LIFETIME));
            drop(live);
            assert!(!flows.answers(&reply, PEER, now));
            flows.note_sent(&udp(node, server), PEER, now);
            assert!(!flows.answers(&reply, PEER, now));
            let replacement = Arc::new(());
            flows.bind(node, server, Arc::downgrade(&replacement));
            assert!(!flows.answers(&reply, PEER, now));
            flows.note_sent(&udp(node, server), PEER, now);
            assert!(flows.answers(&reply, PEER, now));
        }
    }

    #[test]
    fn source_updates_only_revoke_replies_for_changed_owners() {
        use ts_bart::{RoutingTable, Table};
        let mut dp = crate::DataPlane::new(ts_tunnel::NodeKeyPair::random());
        let local = at("100.64.0.1:51234");
        let remote = at("100.64.0.2:60000");
        let now = Instant::now();
        let live = Arc::new(());
        let routes = |owner, other| {
            let mut routes = Table::default();
            routes.insert("100.64.0.0/10".parse().unwrap(), PEER);
            routes.insert("100.64.0.2/32".parse().unwrap(), owner);
            routes.insert("100.64.0.3/32".parse().unwrap(), other);
            Arc::new(routes)
        };
        dp.set_source_filter(routes(PEER, PeerId(8)));
        dp.udp_flows.bind(local, remote, Arc::downgrade(&live));
        dp.udp_flows.note_sent(&udp(local, remote), PEER, now);
        let allowed = |dp: &crate::DataPlane| dp.udp_flows.answers(&udp(remote, local), PEER, now);
        dp.set_source_filter(routes(PEER, PeerId(8)));
        assert!(allowed(&dp));
        dp.set_source_filter(routes(PEER, PeerId(9)));
        assert!(allowed(&dp));
        dp.set_source_filter(routes(PeerId(8), PeerId(9)));
        assert!(!allowed(&dp));
        dp.set_source_filter(routes(PEER, PeerId(9)));
        assert!(!allowed(&dp));
    }

    #[test]
    fn changes_to_filters_and_peer_identity_revoke_udp_replies() {
        let mut dp = crate::DataPlane::new(ts_tunnel::NodeKeyPair::random());
        let local = at("100.64.0.1:51234");
        let peer = at("100.64.0.2:60000");
        let sent = udp(local, peer);
        let reply = udp(peer, local);
        let now = Instant::now();
        let live = Arc::new(());
        dp.set_tcp_peer(PEER, "first".into(), [peer.ip(); 2]);
        dp.udp_flows.bind(local, peer, Arc::downgrade(&live));
        let allowed = |dp: &crate::DataPlane| dp.udp_flows.answers(&reply, PEER, now);
        dp.udp_flows.note_sent(&sent, PEER, now);
        assert!(allowed(&dp));
        dp.set_packet_filter(Arc::new(ts_packetfilter::DropAllFilter));
        assert!(!allowed(&dp));
        dp.udp_flows.note_sent(&sent, PEER, now);
        assert!(allowed(&dp));
        dp.set_source_filter(Arc::new(ts_bart::Table::default()));
        assert!(!allowed(&dp));
        dp.udp_flows.note_sent(&sent, PEER, now);
        assert!(allowed(&dp));
        dp.set_tcp_peer(PEER, "first".into(), [at("100.64.0.3:60000").ip(); 2]);
        assert!(!allowed(&dp));
        dp.set_tcp_peer(PEER, "first".into(), [peer.ip(); 2]);
        dp.udp_flows.bind(local, peer, Arc::downgrade(&live));
        dp.udp_flows.note_sent(&sent, PEER, now);
        assert!(allowed(&dp));
        // Even the same numeric peer ID cannot inherit the binding.
        dp.set_tcp_peer(PEER, "second".into(), [peer.ip(); 2]);
        dp.udp_flows.note_sent(&sent, PEER, now);
        assert!(!allowed(&dp));
        dp.udp_flows.bind(local, peer, Arc::downgrade(&live));
        dp.udp_flows.note_sent(&sent, PEER, now);
        assert!(allowed(&dp));
        dp.retain_tcp_peers(|_, _, _| false);
        assert!(!allowed(&dp));
    }

    #[cfg(feature = "async_tokio")]
    #[tokio::test]
    async fn restarted_netstacks_reject_old_udp_client_events() {
        use crate::async_tokio::{DataPlane, StackEvent};
        let (dp, _disco, _stun, _peers) = DataPlane::new(ts_tunnel::NodeKeyPair::random());
        let node = at("100.64.0.1:51234");
        let server = at("100.64.0.2:60000");
        let live = Arc::new(());
        let bind = || StackEvent::UdpClient(node, server, Arc::downgrade(&live));
        for (epoch, event, can_reply) in [
            (1, StackEvent::Started, false),
            (1, bind(), true),
            (2, StackEvent::Started, false),
            (1, bind(), false),
            (2, bind(), true),
        ] {
            dp.stack_input.send((epoch, event)).unwrap();
            dp.step().await;
            let mut state = dp.inner().await;
            let now = Instant::now();
            state.udp_flows.note_sent(&udp(node, server), PEER, now);
            assert_eq!(
                state.udp_flows.answers(&udp(server, node), PEER, now),
                can_reply
            );
        }
    }

    #[test]
    fn flows_past_the_most_forget_the_one_sent_on_longest_ago() {
        let mut flows = UdpFlows::default();
        let live = Arc::new(());
        let server = at("100.64.0.2:60000");
        let node = |port: u16| SocketAddr::new("100.64.0.1".parse().unwrap(), port);
        let start = Instant::now();
        for port in 0..MOST as u16 {
            let local = node(10000 + port);
            flows.bind(local, server, Arc::downgrade(&live));
            flows.note_sent(
                &udp(local, server),
                PEER,
                start + Duration::from_millis(port.into()),
            );
        }
        let now = start + Duration::from_secs(1);
        flows.note_sent(&udp(node(10000), server), PEER, now);
        flows.bind(node(20000), server, Arc::downgrade(&live));
        flows.note_sent(&udp(node(20000), server), PEER, now);
        assert_eq!(flows.replies.len(), MOST);
        assert!(flows.answers(&udp(server, node(10000)), PEER, now));
        assert!(!flows.answers(&udp(server, node(10001)), PEER, now));
        assert!(flows.answers(&udp(server, node(20000)), PEER, now));
    }
}
