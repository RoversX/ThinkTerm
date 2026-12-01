use alloc::vec;

use smoltcp::socket::tcp;

use crate::netcore;

mod listener;
mod stream;

pub use listener::{ListenerHandle, TcpListenerState};

impl netcore::Netstack {
    fn tcp_buffer(&self) -> tcp::SocketBuffer<'static> {
        tcp::SocketBuffer::new(vec![0; self.config.tcp_buffer_size])
    }
}

// ThinkTerm (lost peers): everything from here down is ours.

/// How long a connection may go without a packet from its peer -- an answer to what it sent, or
/// to a keep-alive -- before it is aborted, and how long it may sit idle before a keep-alive
/// asks. Without them a peer that goes away without a word, a laptop put to sleep, leaves the
/// connection retrying forever, and a connect nobody waits for any more lingers too.
const PEER_TIMEOUT: smoltcp::time::Duration = smoltcp::time::Duration::from_secs(600);
const KEEP_ALIVE: smoltcp::time::Duration = smoltcp::time::Duration::from_secs(120);

/// Has `socket` notice a peer that went away, as the system's own TCP would.
fn notice_lost_peers(socket: &mut tcp::Socket) {
    socket.set_timeout(Some(PEER_TIMEOUT));
    socket.set_keep_alive(Some(KEEP_ALIVE));
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;
    use core::net::SocketAddr;

    use smoltcp::{socket::Socket, time::Duration, time::Instant};

    use super::{KEEP_ALIVE, PEER_TIMEOUT};
    use crate::netcore::{
        Config, Netstack,
        command::tcp::{listen::Command as TcpListenCommand, stream::Command as TcpStreamCommand},
    };

    /// The timeout and keep-alive of every TCP socket the netstack holds.
    fn liveness(netstack: &Netstack) -> Vec<(Option<Duration>, Option<Duration>)> {
        netstack
            .socket_set
            .iter()
            .filter_map(|(_, socket)| match socket {
                Socket::Tcp(socket) => Some((socket.timeout(), socket.keep_alive())),
                _ => None,
            })
            .collect()
    }

    fn addr(addr: &str) -> SocketAddr {
        addr.parse().unwrap()
    }

    #[test]
    fn a_connection_notices_a_peer_that_went_away() {
        let mut netstack = Netstack::new(Config::default(), Instant::ZERO);
        netstack.process_tcp_stream(
            TcpStreamCommand::Connect {
                local_endpoint: addr("192.0.2.1:40000"),
                remote_endpoint: addr("198.51.100.7:22"),
            },
            None,
        );
        assert_eq!(liveness(&netstack), [(Some(PEER_TIMEOUT), Some(KEEP_ALIVE))]);
    }

    // ThinkTerm (cancelled connects). Exercise both sides of the stream handoff.
    fn connect_request(
        stack: &mut Netstack,
        remote: SocketAddr,
    ) -> flume::Receiver<crate::netcore::Response> {
        let (resp, waiting) = flume::bounded(1);
        stack.process_one_cmd(crate::netcore::Request {
            command: TcpStreamCommand::Connect {
                local_endpoint: addr("192.0.2.1:40000"),
                remote_endpoint: remote,
            }
            .into(),
            handle: None,
            resp,
            complete_if_channel_dropped: false,
        });
        waiting
    }

    #[test]
    fn cancelling_a_pending_connect_reclaims_its_socket() {
        let mut stack = Netstack::new(Config::default(), Instant::ZERO);
        let waiting = connect_request(&mut stack, addr("198.51.100.7:22"));
        assert_eq!(stack.socket_set.iter().count(), 1);
        drop(waiting);
        stack.pump_waiters();
        assert_eq!(stack.socket_set.iter().count(), 0);
    }

    #[test]
    fn a_completed_connect_releases_the_socket_unless_the_caller_takes_it() {
        use crate::netcore::{Response, command::tcp::stream};
        use smoltcp::phy::{Loopback, Medium};

        for take_stream in [false, true] {
            let mut stack = Netstack::new(Config::default(), Instant::ZERO);
            let local = addr("192.0.2.1:22");
            assert!(stack.direct_set_ips([local.ip()]));
            stack.process_tcp_listen(
                TcpListenCommand::Listen {
                    local_endpoint: local,
                },
                None,
            );
            let waiting = connect_request(&mut stack, local);
            let mut dev = Loopback::new(Medium::Ip);
            stack.poll_device_io(Instant::ZERO, &mut dev);
            assert!(!waiting.is_empty(), "the connection reply is buffered");
            let Response::TcpStream(stream::Response::Connected { handle, claim }) =
                waiting.try_recv().unwrap()
            else {
                panic!("expected the connected stream")
            };
            if take_stream {
                claim.send(()).unwrap();
            } else {
                drop(claim);
            }
            drop(waiting);
            let held = |stack: &Netstack| stack.socket_set.iter().any(|(h, _)| h == handle);
            stack.pump_waiters();
            // Not taken, it is reset rather than forgotten: kept until the
            // reset has gone out, then gone.
            assert!(held(&stack));
            stack.poll_device_io(Instant::ZERO, &mut dev);
            assert_eq!(held(&stack), take_stream);
        }
    }

    // ThinkTerm (listener limits): a listener on `local`, which an address of the stack's.
    fn listen_on(stack: &mut Netstack, local: SocketAddr) -> super::ListenerHandle {
        use crate::netcore::{Response, command::tcp::listen};
        assert!(stack.direct_set_ips([local.ip()]));
        let Response::TcpListen(listen::Response::Listening { handle }) = stack.process_tcp_listen(
            TcpListenCommand::Listen {
                local_endpoint: local,
            },
            None,
        ) else {
            panic!("expected a listener")
        };
        handle
    }

    // ThinkTerm (listener limits): a connection from `port` of the same address to `local`, its
    // reply held as a caller waiting for it would; polled once at `now`.
    fn connect_from(
        stack: &mut Netstack,
        dev: &mut smoltcp::phy::Loopback,
        now: Instant,
        local: SocketAddr,
        port: u16,
    ) -> flume::Receiver<crate::netcore::Response> {
        let (resp, answer) = flume::bounded(1);
        stack.process_one_cmd(crate::netcore::Request {
            command: TcpStreamCommand::Connect {
                local_endpoint: SocketAddr::new(local.ip(), port),
                remote_endpoint: local,
            }
            .into(),
            handle: None,
            resp,
            complete_if_channel_dropped: false,
        });
        stack.poll_device_io(now, dev);
        stack.pump_waiters();
        answer
    }

    // ThinkTerm (listener limits): polled three more times, 20 ms apart, the clock left at the
    // last: the handshakes under way finish over them.
    fn finish_handshakes(
        stack: &mut Netstack,
        dev: &mut smoltcp::phy::Loopback,
        from: &mut Instant,
    ) {
        for _ in 0..3 {
            *from += Duration::from_millis(20);
            stack.poll_device_io(*from, dev);
            stack.pump_waiters();
        }
    }

    // ThinkTerm (listener limits): the remote ports of every connection an accept hands over,
    // in order, until there is none.
    fn accept_all(stack: &mut Netstack, listener: super::ListenerHandle) -> Vec<u16> {
        use crate::netcore::{Response, command::tcp::listen};
        let mut ports = Vec::new();
        while let Response::TcpListen(listen::Response::Accepted { remote, .. }) =
            stack.process_tcp_listen(TcpListenCommand::Accept { handle: listener }, None)
        {
            ports.push(remote.port());
        }
        ports
    }

    // ThinkTerm (listener limits): a bare SYN to `local` from `port` of an address that is not
    // the stack's, whose SYN-ACK goes nowhere: a peer that never finishes the handshake. Polled
    // once at `now`.
    fn bare_syn(
        stack: &mut Netstack,
        dev: &mut smoltcp::phy::Loopback,
        now: Instant,
        local: SocketAddr,
        port: u16,
    ) {
        use smoltcp::phy::{ChecksumCapabilities, Device, TxToken};
        use smoltcp::wire::{
            IpAddress, IpProtocol, Ipv4Address, Ipv4Packet, Ipv4Repr, TcpControl, TcpPacket,
            TcpRepr, TcpSeqNumber,
        };

        let core::net::IpAddr::V4(dst) = local.ip() else {
            panic!("an IPv4 address")
        };
        let src = Ipv4Address::new(198, 51, 100, 9);
        let tcp = TcpRepr {
            src_port: port,
            dst_port: local.port(),
            control: TcpControl::Syn,
            seq_number: TcpSeqNumber(1),
            ack_number: None,
            window_len: 64240,
            window_scale: None,
            max_seg_size: None,
            sack_permitted: false,
            sack_ranges: [None; 3],
            timestamp: None,
            payload: &[],
        };
        let ip = Ipv4Repr {
            src_addr: src,
            dst_addr: dst,
            next_header: IpProtocol::Tcp,
            payload_len: tcp.buffer_len(),
            hop_limit: 64,
        };
        let checksums = ChecksumCapabilities::default();
        let token = dev.transmit(now).expect("the loopback takes a packet");
        token.consume(ip.buffer_len() + tcp.buffer_len(), |buf| {
            let mut packet = Ipv4Packet::new_unchecked(&mut *buf);
            ip.emit(&mut packet, &checksums);
            tcp.emit(
                &mut TcpPacket::new_unchecked(packet.payload_mut()),
                &IpAddress::Ipv4(src),
                &IpAddress::Ipv4(dst),
                &checksums,
            );
        });
        stack.poll_device_io(now, dev);
        stack.pump_waiters();
    }

    // ThinkTerm (listener limits): handshakes never finished do not shut the port. Past
    // MAX_HALF_OPEN the oldest of them is reset to make room, and gone from the stack once the
    // reset is out: a connection that comes after as many as any peer sends gets through.
    #[test]
    fn a_full_listener_makes_room_by_resetting_the_oldest_handshake() {
        use super::listener::MAX_HALF_OPEN;
        use smoltcp::phy::{Loopback, Medium};

        let mut stack = Netstack::new(Config::default(), Instant::ZERO);
        let local = addr("192.0.2.1:22");
        let listener = listen_on(&mut stack, local);
        let mut dev = Loopback::new(Medium::Ip);
        let mut now = Instant::ZERO;
        for n in 0..MAX_HALF_OPEN + 10 {
            bare_syn(&mut stack, &mut dev, now, local, 5000 + n as u16);
            assert!(stack.tcp_listeners[&listener].kept() <= MAX_HALF_OPEN);
        }
        assert_eq!(stack.tcp_listeners[&listener].kept(), MAX_HALF_OPEN);

        let _answer = connect_from(&mut stack, &mut dev, now, local, 40000);
        finish_handshakes(&mut stack, &mut dev, &mut now);
        assert_eq!(accept_all(&mut stack, listener), [40000]);
        // What is left: the handshakes still kept, the one accepted and its caller's end, and
        // the one listening.
        assert_eq!(stack.socket_set.iter().count(), (MAX_HALF_OPEN - 1) + 2 + 1);
    }

    // ThinkTerm (listener limits): connections nobody accepts are kept up to MAX_HALF_OPEN; once
    // every one kept has finished its handshake, a new one is turned away, and those kept stay.
    #[test]
    fn a_listener_nobody_accepts_from_turns_new_connections_away() {
        use super::listener::MAX_HALF_OPEN;
        use smoltcp::phy::{Loopback, Medium};

        let mut stack = Netstack::new(Config::default(), Instant::ZERO);
        let local = addr("192.0.2.1:22");
        let listener = listen_on(&mut stack, local);
        let mut dev = Loopback::new(Medium::Ip);
        let mut now = Instant::ZERO;
        let _kept: Vec<_> = (0..MAX_HALF_OPEN)
            .map(|n| connect_from(&mut stack, &mut dev, now, local, 40000 + n as u16))
            .collect();
        finish_handshakes(&mut stack, &mut dev, &mut now);
        let turned_away: Vec<_> = (0..10)
            .map(|n| connect_from(&mut stack, &mut dev, now, local, 41000 + n as u16))
            .collect();
        stack.poll_device_io(now, &mut dev);
        stack.pump_waiters();
        for answer in &turned_away {
            assert!(
                matches!(answer.try_recv(), Ok(crate::netcore::Response::Error(_))),
                "turned away"
            );
        }
        assert_eq!(stack.tcp_listeners[&listener].kept(), MAX_HALF_OPEN);
        let first: Vec<u16> = (0..MAX_HALF_OPEN).map(|n| 40000 + n as u16).collect();
        assert_eq!(accept_all(&mut stack, listener), first);
    }

    // ThinkTerm (listener limits): a socket the stack reset stays until its RST has gone out --
    // kept while nothing can be sent -- and goes once it has.
    #[test]
    fn a_reset_socket_is_kept_until_its_reset_has_gone_out() {
        use crate::netcore::{Response, command::tcp::stream};
        use smoltcp::phy::{Device, DeviceCapabilities, Loopback, Medium, RxToken, TxToken};

        /// A link that takes nothing and brings nothing, as one whose queue is full.
        struct Stalled;
        struct Nothing;
        impl RxToken for Nothing {
            fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
                f(&[])
            }
        }
        impl TxToken for Nothing {
            fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
                f(&mut alloc::vec![0u8; len])
            }
        }
        impl Device for Stalled {
            type RxToken<'a> = Nothing;
            type TxToken<'a> = Nothing;
            fn receive(&mut self, _: Instant) -> Option<(Nothing, Nothing)> {
                None
            }
            fn transmit(&mut self, _: Instant) -> Option<Nothing> {
                None
            }
            fn capabilities(&self) -> DeviceCapabilities {
                let mut capabilities = DeviceCapabilities::default();
                capabilities.medium = Medium::Ip;
                capabilities.max_transmission_unit = 1500;
                capabilities
            }
        }

        let mut stack = Netstack::new(Config::default(), Instant::ZERO);
        let local = addr("192.0.2.1:22");
        let _listener = listen_on(&mut stack, local);
        let mut dev = Loopback::new(Medium::Ip);
        let mut now = Instant::ZERO;
        let answer = connect_from(&mut stack, &mut dev, now, local, 40000);
        finish_handshakes(&mut stack, &mut dev, &mut now);
        let Ok(Response::TcpStream(stream::Response::Connected { handle, claim })) =
            answer.try_recv()
        else {
            panic!("expected the connected stream")
        };
        let held = |stack: &Netstack| stack.socket_set.iter().any(|(h, _)| h == handle);
        // Its caller gone: the stack resets it.
        drop(claim);
        stack.pump_waiters();
        stack.poll_device_io(now, &mut Stalled);
        stack.drain_tcp_closes();
        assert!(held(&stack), "kept while its RST cannot go out");
        stack.poll_device_io(now, &mut dev);
        assert!(!held(&stack), "gone with its RST");
    }

    // ThinkTerm (listener limits): connections whose peers went before anyone accepted them
    // no longer count among those waiting, so they turn no new one away.
    #[test]
    fn connections_gone_before_an_accept_no_longer_count_as_waiting() {
        use super::listener::MAX_HALF_OPEN;
        use smoltcp::phy::{Loopback, Medium};

        let mut stack = Netstack::new(Config::default(), Instant::ZERO);
        let local = addr("192.0.2.1:22");
        let listener = listen_on(&mut stack, local);
        let mut dev = Loopback::new(Medium::Ip);
        let mut now = Instant::ZERO;
        let waiting: Vec<_> = (0..MAX_HALF_OPEN)
            .map(|n| connect_from(&mut stack, &mut dev, now, local, 40000 + n as u16))
            .collect();
        finish_handshakes(&mut stack, &mut dev, &mut now);
        assert!(matches!(
            stack.process_tcp_listen(TcpListenCommand::Accept { handle: listener }, None),
            crate::netcore::Response::TcpListen(crate::netcore::command::tcp::listen::Response::Accepted { .. })
        ));
        assert_eq!(stack.tcp_listeners[&listener].unaccepted(), MAX_HALF_OPEN - 1);

        // Their callers give up: each end is reset, the listener's side closed.
        drop(waiting);
        finish_handshakes(&mut stack, &mut dev, &mut now);
        assert_eq!(stack.tcp_listeners[&listener].unaccepted(), 0);

        let _answer = connect_from(&mut stack, &mut dev, now, local, 41000);
        finish_handshakes(&mut stack, &mut dev, &mut now);
        assert_eq!(accept_all(&mut stack, listener), [41000]);
    }

    // ThinkTerm (listener limits): an accept takes the half-open connections established since
    // the last one to those waiting to be accepted, but no more than MAX_UNACCEPTED wait there;
    // the ones past it are reset, and gone from the stack once the reset is out.
    #[test]
    fn an_accept_keeps_no_more_waiting_than_so_many() {
        use super::listener::{MAX_HALF_OPEN, MAX_UNACCEPTED};
        use crate::netcore::{Response, command::tcp::listen};
        use smoltcp::phy::{Loopback, Medium};

        let mut stack = Netstack::new(Config::default(), Instant::ZERO);
        let local = addr("192.0.2.1:22");
        let listener = listen_on(&mut stack, local);
        let mut dev = Loopback::new(Medium::Ip);
        let mut now = Instant::ZERO;
        // Each connection's reply held, as a caller waiting for it would.
        let mut waiting = Vec::new();
        // MAX_HALF_OPEN connections from `first_port` on, each half-open when the listener looks
        // (it does before each poll), then all established.
        let mut connect_many = |stack: &mut Netstack, now: &mut Instant, first_port: u16| {
            for n in 0..MAX_HALF_OPEN {
                waiting.push(connect_from(stack, &mut dev, *now, local, first_port + n as u16));
            }
            finish_handshakes(stack, &mut dev, now);
        };
        let queues = |stack: &Netstack| {
            let state = &stack.tcp_listeners[&listener];
            (state.kept(), state.unaccepted())
        };
        let accept = |stack: &mut Netstack| {
            let accepted =
                stack.process_tcp_listen(TcpListenCommand::Accept { handle: listener }, None);
            assert!(matches!(
                accepted,
                Response::TcpListen(listen::Response::Accepted { .. })
            ));
        };
        assert_eq!(MAX_HALF_OPEN, MAX_UNACCEPTED, "the counts below take them as one");

        connect_many(&mut stack, &mut now, 40000);
        assert_eq!(queues(&stack), (MAX_HALF_OPEN, 0));
        // One accepted: the others established wait to be.
        accept(&mut stack);
        assert_eq!(queues(&stack), (MAX_UNACCEPTED - 1, MAX_UNACCEPTED - 1));

        connect_many(&mut stack, &mut now, 41000);
        assert_eq!(
            queues(&stack),
            (MAX_HALF_OPEN + MAX_UNACCEPTED - 1, MAX_UNACCEPTED - 1)
        );
        // Another accepted: of those established since, only as many join the ones waiting as
        // there is room for, and the rest are reset.
        accept(&mut stack);
        assert_eq!(queues(&stack), (MAX_UNACCEPTED - 1, MAX_UNACCEPTED - 1));

        // Those reset are gone once the reset is out. What is left: every caller's end, those
        // waiting, the two accepted and the one listening.
        stack.poll_device_io(now, &mut dev);
        stack.pump_waiters();
        assert_eq!(
            stack.socket_set.iter().count(),
            2 * MAX_HALF_OPEN + (MAX_UNACCEPTED - 1) + 2 + 1
        );
    }

    #[test]
    fn a_listener_notices_a_peer_that_went_away() {
        let mut netstack = Netstack::new(Config::default(), Instant::ZERO);
        netstack.process_tcp_listen(
            TcpListenCommand::Listen {
                local_endpoint: addr("192.0.2.1:22"),
            },
            None,
        );
        assert_eq!(liveness(&netstack), [(Some(PEER_TIMEOUT), Some(KEEP_ALIVE))]);
    }
}
