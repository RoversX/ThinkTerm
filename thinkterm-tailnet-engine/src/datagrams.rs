//! Datagrams through the node for a process beside it, over a local stream:
//! QUIC's, for the machine's mux server and the clients that reach other
//! machines' (`thinkterm_quic::relay` is the other end). Each datagram goes
//! as a frame:
//!
//! ```text
//! length  2 bytes, big-endian: of what follows it
//! family  1 byte: 4 or 6
//! ip      4 or 16 bytes
//! port    2 bytes, big-endian
//! payload the datagram, at most MAX_DATAGRAM bytes
//! ```
//!
//! Towards the node the address is where the datagram goes; from it, where
//! it came from: the peer's own, which the tailnet checked as the packet
//! came in. Both ends have the format each, and the same tests of it.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// A UDP socket through the node (`node::Shared::udp_bind`).
pub use tailscale::netstack::UdpSocket;

/// The largest datagram a frame carries (see `thinkterm_quic::relay`).
pub const MAX_DATAGRAM: usize = 1452;

/// How much is read off the stream at a time.
const READ_SPACE: usize = 64 * 1024;

/// How long a server's socket may answer an address after it last heard
/// from it, and how many it keeps: QUIC's clients say they are there every
/// 10 seconds, and give up after 30 of silence.
const HEARD_FOR: Duration = Duration::from_secs(5 * 60);
const HEARD_MOST: usize = 1024;

/// Puts the frame of one datagram for `addr` at the end of `out`.
pub fn encode_frame(addr: SocketAddr, payload: &[u8], out: &mut Vec<u8>) -> io::Result<()> {
    if payload.len() > MAX_DATAGRAM {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "a datagram of {} bytes is too large to relay",
                payload.len()
            ),
        ));
    }
    let ip_len = if addr.is_ipv4() { 4 } else { 16 };
    // At most 1 + 16 + 2 + MAX_DATAGRAM: it fits.
    let len = (1 + ip_len + 2 + payload.len()) as u16;
    out.extend_from_slice(&len.to_be_bytes());
    match addr.ip() {
        IpAddr::V4(ip) => {
            out.push(4);
            out.extend_from_slice(&ip.octets());
        }
        IpAddr::V6(ip) => {
            out.push(6);
            out.extend_from_slice(&ip.octets());
        }
    }
    out.extend_from_slice(&addr.port().to_be_bytes());
    out.extend_from_slice(payload);
    Ok(())
}

/// The first frame in `buf`, if all of it is there: its address, where its
/// datagram is in `buf`, and how many bytes of `buf` it takes up.
pub fn decode_frame(buf: &[u8]) -> io::Result<Option<(SocketAddr, std::ops::Range<usize>, usize)>> {
    let Some(len) = buf.get(..2) else {
        return Ok(None);
    };
    let len = usize::from(u16::from_be_bytes([len[0], len[1]]));
    let bad = |why: &str| io::Error::new(io::ErrorKind::InvalidData, format!("relay frame: {why}"));
    let Some(&family) = buf.get(2) else {
        return if len == 0 {
            Err(bad("empty"))
        } else {
            Ok(None)
        };
    };
    let ip_len = match family {
        4 => 4,
        6 => 16,
        _ => return Err(bad("no such address family")),
    };
    if len < 1 + ip_len + 2 {
        return Err(bad("shorter than its address"));
    }
    if len - (1 + ip_len + 2) > MAX_DATAGRAM {
        return Err(bad("larger than any datagram"));
    }
    if buf.len() < 2 + len {
        return Ok(None);
    }
    let ip = &buf[3..3 + ip_len];
    let ip = match family {
        4 => IpAddr::V4(Ipv4Addr::new(ip[0], ip[1], ip[2], ip[3])),
        _ => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(ip);
            IpAddr::V6(Ipv6Addr::from(octets))
        }
    };
    let at = 3 + ip_len;
    let port = u16::from_be_bytes([buf[at], buf[at + 1]]);
    Ok(Some((SocketAddr::new(ip, port), at + 2..2 + len, 2 + len)))
}

/// Where a socket may send.
enum Sends {
    /// A client's: to its server alone, and it takes in nothing else.
    To(SocketAddr),
    /// A server's: to where something came from lately, by when it last
    /// did. It answers, and starts nothing.
    Answering(Mutex<HashMap<SocketAddr, Instant>>),
}

impl Sends {
    fn may_send_to(&self, to: SocketAddr) -> bool {
        match self {
            Self::To(only) => *only == to,
            Self::Answering(heard) => heard
                .lock()
                .unwrap()
                .get(&to)
                .is_some_and(|last| last.elapsed() < HEARD_FOR),
        }
    }

    /// Whether what came from `from` is taken in, noting that it came.
    fn takes_from(&self, from: SocketAddr) -> bool {
        match self {
            Self::To(only) => *only == from,
            Self::Answering(heard) => {
                let mut heard = heard.lock().unwrap();
                if heard.len() >= HEARD_MOST && !heard.contains_key(&from) {
                    heard.retain(|_, last| last.elapsed() < HEARD_FOR);
                    if heard.len() >= HEARD_MOST {
                        let oldest = heard
                            .iter()
                            .min_by_key(|(_, last)| **last)
                            .map(|(at, _)| *at);
                        if let Some(oldest) = oldest {
                            heard.remove(&oldest);
                        }
                    }
                }
                heard.insert(from, Instant::now());
                true
            }
        }
    }
}

/// Carries datagrams between `socket` and the process at the other end of
/// `stream`, framed, until either ends or the node goes. A client's socket
/// (`only` its server) sends to that one address and takes in what comes
/// from it alone; a server's takes in what comes from anyone in the tailnet,
/// and sends only where something came from lately.
pub async fn carry(
    socket: UdpSocket,
    stream: impl AsyncRead + AsyncWrite,
    only: Option<SocketAddr>,
) {
    let sends = match only {
        Some(to) => Sends::To(to),
        None => Sends::Answering(Mutex::new(HashMap::new())),
    };
    let (mut read, mut write) = tokio::io::split(stream);
    let (socket, sends) = (&socket, &sends);
    let outbound = async {
        let mut buf = Vec::with_capacity(READ_SPACE);
        let mut chunk = vec![0u8; READ_SPACE];
        loop {
            let n = match read.read(&mut chunk).await {
                Ok(0) | Err(_) => return,
                Ok(n) => n,
            };
            buf.extend_from_slice(&chunk[..n]);
            let mut start = 0;
            loop {
                let (to, datagram, used) = match decode_frame(&buf[start..]) {
                    Ok(Some(frame)) => frame,
                    Ok(None) => break,
                    Err(err) => {
                        log::warn!("tailnet: datagrams from another process: {err}");
                        return;
                    }
                };
                if sends.may_send_to(to) {
                    match socket.send_to(to, &buf[start..][datagram]).await {
                        Ok(()) => {}
                        // That one could not go -- to an address of the
                        // other family, say -- as on any network.
                        Err(tailscale::netstack::Error::BadRequest(_)) => {}
                        Err(err) => {
                            log::debug!("tailnet: sending a datagram to {to}: {err}");
                            return;
                        }
                    }
                }
                start += used;
            }
            buf.drain(..start);
        }
    };
    let inbound = async {
        let mut frame = Vec::with_capacity(MAX_DATAGRAM + 32);
        loop {
            let (from, datagram) = match socket.recv_from_bytes().await {
                Ok(received) => received,
                Err(err) => {
                    log::debug!("tailnet: receiving datagrams: {err}");
                    return;
                }
            };
            if datagram.len() > MAX_DATAGRAM || !sends.takes_from(from) {
                continue;
            }
            frame.clear();
            if encode_frame(from, &datagram, &mut frame).is_err()
                || write.write_all(&frame).await.is_err()
            {
                return;
            }
        }
    };
    tokio::select! {
        _ = outbound => {}
        _ = inbound => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same bytes are in `thinkterm-quic`'s tests: the process at the
    /// other end of the stream reads and writes frames as these.
    #[test]
    fn frames_are_as_quic_s_relay_has_them() {
        let mut out = Vec::new();
        encode_frame("100.64.0.2:60001".parse().unwrap(), b"hi", &mut out).unwrap();
        assert_eq!(out, [0, 9, 4, 100, 64, 0, 2, 0xea, 0x61, b'h', b'i']);
        let mut out6 = Vec::new();
        encode_frame("[fd7a:115c:a1e0::2]:443".parse().unwrap(), b"", &mut out6).unwrap();
        assert_eq!(
            out6,
            [0, 19, 6, 0xfd, 0x7a, 0x11, 0x5c, 0xa1, 0xe0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 1, 0xbb]
        );
        let (addr, datagram, used) = decode_frame(&out).unwrap().unwrap();
        assert_eq!(addr, "100.64.0.2:60001".parse().unwrap());
        assert_eq!(&out[datagram], b"hi");
        assert_eq!(used, out.len());
        let (addr6, datagram6, used6) = decode_frame(&out6).unwrap().unwrap();
        assert_eq!(addr6, "[fd7a:115c:a1e0::2]:443".parse().unwrap());
        assert!(datagram6.is_empty());
        assert_eq!(used6, out6.len());
    }

    #[test]
    fn a_frame_waits_for_all_of_itself_and_what_is_none_is_refused() {
        let mut out = Vec::new();
        encode_frame("192.0.2.1:9".parse().unwrap(), &[7; 100], &mut out).unwrap();
        for cut in 0..out.len() {
            assert!(decode_frame(&out[..cut]).unwrap().is_none(), "{}", cut);
        }
        assert!(decode_frame(&[0, 7, 5, 1, 2, 3, 4, 0, 1]).is_err());
        assert!(decode_frame(&[0, 5, 6, 1, 2, 3, 4]).is_err());
        assert!(decode_frame(&[0, 0]).is_err());
        let len = (1 + 4 + 2 + MAX_DATAGRAM + 1) as u16;
        let mut big = len.to_be_bytes().to_vec();
        big.push(4);
        assert!(decode_frame(&big).is_err());
        assert!(encode_frame(
            "192.0.2.1:9".parse().unwrap(),
            &[0; MAX_DATAGRAM + 1],
            &mut Vec::new()
        )
        .is_err());
    }

    /// The next frame on `stream`: where it says, and its datagram.
    async fn read_frame(
        stream: &mut (impl AsyncRead + Unpin),
        buf: &mut Vec<u8>,
    ) -> (SocketAddr, Vec<u8>) {
        loop {
            if let Some((at, datagram, used)) = decode_frame(buf).unwrap() {
                let datagram = buf[datagram].to_vec();
                buf.drain(..used);
                return (at, datagram);
            }
            let mut chunk = [0u8; 2048];
            let n = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut chunk))
                .await
                .expect("a frame came")
                .unwrap();
            assert!(n > 0, "the stream ended");
            buf.extend_from_slice(&chunk[..n]);
        }
    }

    /// Two nodes' network stacks, joined: what one sends, the other gets.
    /// A process beside each holds a stream to its socket.
    #[tokio::test]
    async fn datagrams_go_through_the_node_and_come_with_where_they_came_from() {
        use ts_netstack_smoltcp::{netcore::NetstackControl, CreateSocket, HasChannel};
        let (a, b) = ts_netstack_smoltcp::piped_pair(Default::default());
        let (near, far) = (a.command_channel(), b.command_channel());
        let (_a, _b) = (a.spawn_tokio(), b.spawn_tokio());
        let client: SocketAddr = "100.64.0.1:50000".parse().unwrap();
        let other_client: SocketAddr = "100.64.0.1:50001".parse().unwrap();
        let server: SocketAddr = "100.64.0.2:60000".parse().unwrap();
        near.set_ips([client.ip()]).await.unwrap();
        far.set_ips([server.ip()]).await.unwrap();
        let client_socket = near.udp_bind(client).await.unwrap();
        let other_socket = near.udp_bind(other_client).await.unwrap();
        let server_socket = far.udp_bind(server).await.unwrap();
        let (client_end, mut client_process) = tokio::io::duplex(64 * 1024);
        let (server_end, mut server_process) = tokio::io::duplex(64 * 1024);
        let carrying_client = tokio::spawn(carry(client_socket, client_end, Some(server)));
        tokio::spawn(carry(server_socket, server_end, None));
        let (mut at_client, mut at_server) = (Vec::new(), Vec::new());

        let mut frames = Vec::new();
        encode_frame(server, b"hello", &mut frames).unwrap();
        client_process.write_all(&frames).await.unwrap();
        assert_eq!(
            read_frame(&mut server_process, &mut at_server).await,
            (client, b"hello".to_vec())
        );
        // A server takes in what comes from anyone: from where it came.
        other_socket.send_to(server, b"also").await.unwrap();
        assert_eq!(
            read_frame(&mut server_process, &mut at_server).await,
            (other_client, b"also".to_vec())
        );
        // Answered where it came from; the client's takes in its server's
        // alone.
        let mut answer = Vec::new();
        encode_frame(client, b"welcome", &mut answer).unwrap();
        server_process.write_all(&answer).await.unwrap();
        assert_eq!(
            read_frame(&mut client_process, &mut at_client).await,
            (server, b"welcome".to_vec())
        );

        // The process beside the client gone, its socket goes too.
        drop(client_process);
        tokio::time::timeout(Duration::from_secs(5), carrying_client)
            .await
            .expect("the carrying ended with its stream")
            .unwrap();
    }

    #[test]
    fn a_server_answers_only_where_something_came_from() {
        let sends = Sends::Answering(Mutex::new(HashMap::new()));
        let client: SocketAddr = "100.64.0.1:51234".parse().unwrap();
        assert!(!sends.may_send_to(client));
        assert!(sends.takes_from(client));
        assert!(sends.may_send_to(client));
        assert!(!sends.may_send_to("100.64.0.1:51235".parse().unwrap()));
        // Heard from before every one that follows.
        std::thread::sleep(Duration::from_millis(2));
        // Past the most, the one heard from longest ago makes way.
        for port in 0..HEARD_MOST as u16 {
            sends.takes_from(SocketAddr::new("100.64.0.3".parse().unwrap(), 10000 + port));
        }
        let Sends::Answering(heard) = &sends else {
            unreachable!()
        };
        assert_eq!(heard.lock().unwrap().len(), HEARD_MOST);
        assert!(!sends.may_send_to(client));

        let only = Sends::To(client);
        assert!(only.may_send_to(client) && only.takes_from(client));
        let other: SocketAddr = "100.64.0.9:51234".parse().unwrap();
        assert!(!only.may_send_to(other) && !only.takes_from(other));
    }
}
