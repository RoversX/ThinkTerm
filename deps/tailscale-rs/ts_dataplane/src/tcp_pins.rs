//! ThinkTerm (peer pins): enforce a TCP forward's device identity at the
//! same boundary that selects the WireGuard peer for encryption/decryption.
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::Arc,
};
use ts_packet::PacketMut;
use ts_transport::PeerId;

pub(crate) struct Owner {
    pub stable_id: String,
    pub addresses: [IpAddr; 2],
}

#[derive(Default)]
pub(crate) struct TcpPins {
    // Indexed by remote IP so ordinary traffic avoids transport parsing.
    flows: HashMap<IpAddr, HashMap<(SocketAddr, u16), Arc<str>>>,
    pub owners: HashMap<PeerId, Owner>,
}

impl TcpPins {
    pub fn reset(&mut self) {
        self.flows.clear();
    }
    pub fn bind(&mut self, local: SocketAddr, remote: SocketAddr, peer: Arc<str>) {
        self.flows
            .entry(remote.ip())
            .or_default()
            .insert((local, remote.port()), peer);
    }
    pub fn release(&mut self, local: SocketAddr, remote: SocketAddr) {
        if let Some(flows) = self.flows.get_mut(&remote.ip()) {
            flows.remove(&(local, remote.port()));
            if flows.is_empty() {
                self.flows.remove(&remote.ip());
            }
        }
    }
    pub fn allows(&self, packet: &PacketMut, peer: Option<PeerId>, outgoing: bool) -> bool {
        if self.flows.is_empty() {
            return true;
        }
        let remote = if outgoing {
            packet.get_dst_addr()
        } else {
            packet.get_src_addr()
        };
        let Some(remote) = remote else {
            return false;
        };
        let Some(flows) = self.flows.get(&remote) else {
            return true;
        };
        let owner = peer
            .and_then(|id| self.owners.get(&id))
            .filter(|o| o.addresses.contains(&remote))
            .map(|o| o.stable_id.as_str());
        let Ok(ip) = etherparse::IpSlice::from_slice(packet.as_ref()) else {
            return false;
        };
        if ip.is_fragmenting_payload() {
            // A non-initial fragment may begin in the middle of an extension
            // header. Only trust the protocol specified before its payload.
            let next = match &ip {
                etherparse::IpSlice::Ipv4(v4) => Some(v4.header().protocol()),
                etherparse::IpSlice::Ipv6(v6) => {
                    v6.extensions()
                        .clone()
                        .into_iter()
                        .find_map(|header| match header {
                            etherparse::Ipv6ExtensionSlice::Fragment(frag) => {
                                Some(frag.next_header())
                            }
                            _ => None,
                        })
                }
            };
            if matches!(
                next,
                Some(
                    etherparse::IpNumber::UDP
                        | etherparse::IpNumber::ICMP
                        | etherparse::IpNumber::IPV6_ICMP
                )
            ) {
                return true;
            }
            return flows.values().all(|id| Some(id.as_ref()) == owner);
        }
        if ip.payload_ip_number() != etherparse::IpNumber::TCP {
            return true;
        }
        let Ok(tcp) = etherparse::TcpHeaderSlice::from_slice(ip.payload().payload) else {
            return false;
        };
        let (local, port) = if outgoing {
            (
                SocketAddr::new(ip.source_addr(), tcp.source_port()),
                tcp.destination_port(),
            )
        } else {
            (
                SocketAddr::new(ip.destination_addr(), tcp.destination_port()),
                tcp.source_port(),
            )
        };
        flows
            .get(&(local, port))
            .is_none_or(|id| Some(id.as_ref()) == owner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overlay_router::outbound::RouteAction;
    use ts_bart::RoutingTable;

    fn tcp(from: SocketAddr, to: SocketAddr) -> PacketMut {
        let builder = match (from.ip(), to.ip()) {
            (IpAddr::V4(a), IpAddr::V4(b)) => {
                etherparse::PacketBuilder::ipv4(a.octets(), b.octets(), 64)
            }
            (IpAddr::V6(a), IpAddr::V6(b)) => {
                etherparse::PacketBuilder::ipv6(a.octets(), b.octets(), 64)
            }
            _ => unreachable!(),
        };
        let mut bytes = Vec::new();
        builder
            .tcp(from.port(), to.port(), 1, 4096)
            .ack(1)
            .write(&mut bytes, b"fixture")
            .unwrap();
        bytes.into()
    }

    #[test]
    fn moving_a_route_never_sends_a_pinned_flow_to_its_next_owner() {
        for (local, remote, route) in [
            ("100.64.0.1:55555", "100.64.0.2:8000", "100.64.0.2/32"),
            ("[fd00::1]:55555", "[fd00::2]:8000", "fd00::2/128"),
        ] {
            let local: SocketAddr = local.parse().unwrap();
            let remote: SocketAddr = remote.parse().unwrap();
            let (a, b) = (PeerId(1), PeerId(2));
            let mut dp = crate::DataPlane::new(ts_tunnel::NodeKeyPair::random());
            for id in [a, b] {
                let key = ts_tunnel::NodeKeyPair::random().public;
                dp.wireguard.upsert_peer(ts_tunnel::PeerConfig::new(
                    ts_tunnel::PeerId(id.0),
                    key,
                    [0; 32],
                ));
                dp.ur_out
                    .table
                    .insert(id, (1.into(), ts_transport::DynEndpoint::derp(key)));
            }
            dp.set_tcp_peer(a, "model".into(), [remote.ip(); 2]);
            dp.set_tcp_peer(b, "replacement".into(), [remote.ip(); 2]);
            dp.tcp_pins.bind(local, remote, "model".into());
            let mut routes = ts_bart::Table::default();
            routes.insert(route.parse().unwrap(), RouteAction::Wireguard(a));
            dp.or_out.swap(routes);
            let queued = tcp(local, remote);
            assert!(
                !dp.process_outbound(vec![queued.clone()])
                    .to_peers
                    .is_empty()
            );
            assert!(dp.active_peers.contains_key(&a));
            let mut routes = ts_bart::Table::default();
            routes.insert(route.parse().unwrap(), RouteAction::Wireguard(b));
            dp.or_out.swap(routes);
            assert!(
                dp.process_outbound(vec![queued.clone()])
                    .to_peers
                    .is_empty()
            );
            assert!(!dp.active_peers.contains_key(&b));
            assert!(!dp.tcp_pins.allows(&tcp(remote, local), Some(b), false));
            assert!(dp.tcp_pins.allows(&tcp(remote, local), Some(a), false));
            let mut routes = ts_bart::Table::default();
            routes.insert(route.parse().unwrap(), RouteAction::Loopback(3.into()));
            dp.or_out.swap(routes);
            assert!(
                dp.process_outbound(vec![queued.clone()])
                    .loopback
                    .is_empty()
            );
            assert!(dp.tcp_pins.allows(
                &tcp(SocketAddr::new(local.ip(), local.port() + 1), remote),
                Some(b),
                true
            ));
            dp.tcp_pins.release(local, remote);
            assert!(dp.tcp_pins.allows(&queued, Some(b), true));
        }
    }

    #[test]
    fn tcp_fragments_stay_pinned_and_udp_fragments_keep_their_normal_route() {
        let local = "100.64.0.1:55555".parse().unwrap();
        let remote = "100.64.0.2:8000".parse().unwrap();
        let mut pins = TcpPins::default();
        pins.bind(local, remote, "model".into());
        let mut fragment = tcp(local, remote);
        fragment[6] = 0x20;
        assert!(!pins.allows(&fragment, Some(PeerId(2)), true));
        fragment[9] = etherparse::IpNumber::UDP.0;
        assert!(pins.allows(&fragment, Some(PeerId(2)), true));
    }

    #[test]
    fn tracker_id_reuse_drops_the_previous_wireguard_session_before_upsert() {
        let mut dp = crate::DataPlane::new(ts_tunnel::NodeKeyPair::random());
        let peer = PeerId(7);
        let wire = ts_tunnel::PeerId(7);
        let old_key = ts_tunnel::NodeKeyPair::random().public;
        dp.wireguard
            .upsert_peer(ts_tunnel::PeerConfig::new(wire, old_key, [0; 32]));
        dp.set_tcp_peer(peer, "old".into(), ["100.64.0.2".parse().unwrap(); 2]);
        dp.retain_tcp_peers(|_, id, key| id == "new" && key == Some(old_key));
        assert!(dp.wireguard.peer_key(wire).is_none());
        assert!(!dp.tcp_pins.owners.contains_key(&peer));
    }
}
