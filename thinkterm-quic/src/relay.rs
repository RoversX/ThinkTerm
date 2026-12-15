//! QUIC through a network that another process of this machine holds: the
//! built-in tailnet, whose node `thinkterm-tailnet` runs in a process of
//! its own, with a network stack of its own that nothing else on the
//! machine routes through.
//!
//! That process hands over a local stream (see `thinkterm-tailnet`), and
//! the datagrams go over it both ways, each one framed:
//!
//! ```text
//! length  2 bytes, big-endian: of what follows it
//! family  1 byte: 4 or 6
//! ip      4 or 16 bytes
//! port    2 bytes, big-endian
//! payload the datagram, at most MAX_DATAGRAM bytes
//! ```
//!
//! Towards that process the address is where a datagram goes; from it,
//! where it came from: the real address of the machine in the tailnet, so
//! a server's checks of where an attempt comes from hold as they do on
//! any network. The process sends each datagram on, or drops it, as a
//! network does; it is what keeps them inside the tailnet (and a client's
//! to the one machine it asked for).
//!
//! A relay that ends -- that process gone, or its node -- takes nothing
//! more and sends nowhere: [`Relay::ended`] says so, and what rode it is
//! closed by whoever waits on that.

use event_listener::{Event, EventListener};
use smol::Async;
use std::collections::VecDeque;
use std::fmt;
use std::future::Future;
use std::io::{self, IoSliceMut, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::task::{Context, Poll};

/// The largest datagram a frame carries: the largest QUIC packet over a
/// path with Ethernet's MTU. What QUIC sends through a relay is smaller
/// still: it keeps to 1200 bytes there (see `may_fragment`), which fits
/// the tailnet's 1280-byte MTU with an IPv6 header.
pub const MAX_DATAGRAM: usize = 1452;

/// The most of a frame that is not the datagram: the length, and an IPv6
/// address with its port.
const MAX_HEADER: usize = 2 + 1 + 16 + 2;

/// What may wait to be written to the stream: past it, QUIC is told to
/// wait (`WouldBlock`), as a socket whose buffer is full tells it.
const QUEUED_MOST: usize = 256 * 1024;

/// How much is read off the stream at a time.
const READ_SPACE: usize = 64 * 1024;

/// The stream to the process that carries the datagrams, as it was handed
/// over.
#[cfg(unix)]
pub type Carrier = std::os::fd::OwnedFd;
#[cfg(windows)]
pub type Carrier = std::os::windows::io::OwnedSocket;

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

/// The first frame in `buf`, if all of it is there: its address, where
/// its datagram is in `buf`, and how many bytes of `buf` it takes up.
pub fn decode_frame(buf: &[u8]) -> io::Result<Option<(SocketAddr, std::ops::Range<usize>, usize)>> {
    let Some(len) = buf.get(..2) else {
        return Ok(None);
    };
    let len = usize::from(u16::from_be_bytes([len[0], len[1]]));
    let bad = |why: &str| io::Error::new(io::ErrorKind::InvalidData, format!("relay frame: {why}"));
    let Some(&family) = buf.get(2) else {
        // The family comes with the length, or the frame is too short to
        // be one: either way, wait for the rest of it.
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

/// What the locks here guard is whole after any one statement.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The datagrams of a QUIC endpoint, over a stream to the process that
/// carries them.
pub struct Relay {
    io: Arc<Async<socket2::Socket>>,
    /// The address the datagrams leave from, in the other network.
    local: SocketAddr,
    /// A client's: the one address it sends to and hears from.
    only: Option<SocketAddr>,
    out: Mutex<Out>,
    /// Told when a frame is queued, and when the relay goes.
    to_write: Event,
    /// Told when a frame has left the queue, and when the relay ends.
    room: Event,
    inbox: Mutex<Inbox>,
    over: AtomicBool,
    /// Told when the relay ends.
    ended: Event,
}

/// Frames waiting to be written to the stream.
#[derive(Default)]
struct Out {
    frames: VecDeque<Vec<u8>>,
    bytes: usize,
}

/// What was read off the stream and not taken yet: `buf[start..]`.
#[derive(Default)]
struct Inbox {
    buf: Vec<u8>,
    start: usize,
}

impl fmt::Debug for Relay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Relay")
            .field("local", &self.local)
            .field("only", &self.only)
            .field("over", &self.is_over())
            .finish()
    }
}

impl Relay {
    /// Starts relaying over `carrier`, the datagrams leaving from `local`;
    /// for a client, to and from `only` alone. Its writing runs on the
    /// QUIC threads.
    pub fn start(
        carrier: Carrier,
        local: SocketAddr,
        only: Option<SocketAddr>,
    ) -> io::Result<Arc<Self>> {
        let io = Arc::new(Async::new(socket2::Socket::from(carrier))?);
        let relay = Arc::new(Self {
            io: Arc::clone(&io),
            local,
            only,
            out: Mutex::new(Out::default()),
            to_write: Event::new(),
            room: Event::new(),
            inbox: Mutex::new(Inbox::default()),
            over: AtomicBool::new(false),
            ended: Event::new(),
        });
        crate::runtime::spawn(write_out(Arc::downgrade(&relay), io)).detach();
        Ok(relay)
    }

    /// The address the datagrams leave from.
    pub fn local(&self) -> SocketAddr {
        self.local
    }

    pub fn is_over(&self) -> bool {
        self.over.load(Ordering::Acquire)
    }

    /// Once the relay has ended: the stream closed, broken, or carrying
    /// something that is not frames.
    pub fn ended(&self) -> impl Future<Output = ()> + '_ {
        async move {
            loop {
                if self.is_over() {
                    return;
                }
                let listener = self.ended.listen();
                if self.is_over() {
                    return;
                }
                listener.await;
            }
        }
    }

    fn end(&self, why: &dyn fmt::Display) {
        if !self.over.swap(true, Ordering::AcqRel) {
            log::info!("QUIC: the relay from {} ended: {why}", self.local);
            let _ = self.io.get_ref().shutdown(std::net::Shutdown::Both);
            self.ended.notify(usize::MAX);
            self.room.notify(usize::MAX);
            self.to_write.notify(usize::MAX);
        }
    }

    fn has_room(&self) -> bool {
        self.is_over() || lock(&self.out).bytes + MAX_HEADER + MAX_DATAGRAM <= QUEUED_MOST
    }

    fn queue(&self, destination: SocketAddr, datagram: &[u8]) -> io::Result<()> {
        let mut frame = Vec::with_capacity(MAX_HEADER + datagram.len());
        encode_frame(destination, datagram, &mut frame)?;
        let mut out = lock(&self.out);
        if out.bytes + frame.len() > QUEUED_MOST {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        out.bytes += frame.len();
        out.frames.push_back(frame);
        drop(out);
        self.to_write.notify(1);
        Ok(())
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        // The writer holds the stream, not the relay: it finds the relay
        // gone, and the stream shut, and stops.
        let _ = self.io.get_ref().shutdown(std::net::Shutdown::Both);
        self.to_write.notify(usize::MAX);
    }
}

/// Writes the frames `relay` queues to its stream, `io`, until the relay
/// ends or goes.
async fn write_out(relay: Weak<Relay>, io: Arc<Async<socket2::Socket>>) {
    loop {
        let frame = loop {
            let Some(strong) = relay.upgrade() else {
                return;
            };
            if strong.is_over() {
                return;
            }
            let popped = {
                let mut out = lock(&strong.out);
                let frame = out.frames.pop_front();
                if let Some(frame) = &frame {
                    out.bytes -= frame.len();
                }
                frame
            };
            if let Some(frame) = popped {
                strong.room.notify(usize::MAX);
                break frame;
            }
            let listener: EventListener = strong.to_write.listen();
            // Queued between the look and the listening: written at once.
            if !lock(&strong.out).frames.is_empty() || strong.is_over() {
                continue;
            }
            drop(strong);
            listener.await;
        };
        let mut at = 0;
        while at < frame.len() {
            match io.write_with(|socket| (&*socket).write(&frame[at..])).await {
                Ok(0) => {
                    if let Some(relay) = relay.upgrade() {
                        relay.end(&"the stream takes nothing more");
                    }
                    return;
                }
                Ok(n) => at += n,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => {
                    if let Some(relay) = relay.upgrade() {
                        relay.end(&err);
                    }
                    return;
                }
            }
        }
    }
}

impl quinn::AsyncUdpSocket for Relay {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn quinn::UdpPoller>> {
        Box::pin(Room {
            relay: self,
            waiting: None,
        })
    }

    fn try_send(&self, transmit: &quinn::udp::Transmit) -> io::Result<()> {
        // Gone where the relay went, as a datagram on a network that is
        // down goes: whoever waits on `ended` closes what rode it.
        if self.is_over() {
            return Ok(());
        }
        // A client's go to its server alone; the process carrying them
        // would drop any other.
        if self.only.is_some_and(|only| only != transmit.destination) {
            return Ok(());
        }
        let size = transmit
            .segment_size
            .unwrap_or(transmit.contents.len())
            .max(1);
        if transmit.contents.len() > size {
            // Several datagrams in one: all of them or none.
            let needed: usize = transmit
                .contents
                .chunks(size)
                .map(|chunk| MAX_HEADER + chunk.len())
                .sum();
            if lock(&self.out).bytes + needed > QUEUED_MOST {
                return Err(io::ErrorKind::WouldBlock.into());
            }
        }
        for datagram in transmit.contents.chunks(size) {
            self.queue(transmit.destination, datagram)?;
        }
        Ok(())
    }

    fn poll_recv(
        &self,
        cx: &mut Context,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [quinn::udp::RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut inbox = lock(&self.inbox);
        loop {
            let mut taken = 0;
            while taken < bufs.len().min(meta.len()) {
                let Inbox { buf, start } = &mut *inbox;
                match decode_frame(&buf[*start..]) {
                    Ok(Some((from, datagram, used))) => {
                        let datagram = *start + datagram.start..*start + datagram.end;
                        *start += used;
                        if self.only.is_some_and(|only| only != from) {
                            continue;
                        }
                        let len = datagram.len().min(bufs[taken].len());
                        bufs[taken][..len]
                            .copy_from_slice(&buf[datagram.start..datagram.start + len]);
                        let mut got = quinn::udp::RecvMeta::default();
                        got.addr = from;
                        got.len = len;
                        got.stride = len;
                        got.ecn = None;
                        got.dst_ip = Some(self.local.ip());
                        meta[taken] = got;
                        taken += 1;
                    }
                    Ok(None) => break,
                    Err(err) => {
                        drop(inbox);
                        self.end(&err);
                        return Poll::Pending;
                    }
                }
            }
            if taken > 0 {
                let Inbox { buf, start } = &mut *inbox;
                if *start >= buf.len() {
                    buf.clear();
                    *start = 0;
                }
                return Poll::Ready(Ok(taken));
            }
            // An ended relay takes nothing more, and is not to be polled
            // again and again: what rode it is closed instead.
            if self.is_over() {
                return Poll::Pending;
            }
            let Inbox { buf, start } = &mut *inbox;
            if *start > 0 {
                buf.drain(..*start);
                *start = 0;
            }
            let have = buf.len();
            buf.resize(have + READ_SPACE, 0);
            let read = (&*self.io.get_ref()).read(&mut buf[have..]);
            buf.truncate(have + *read.as_ref().unwrap_or(&0));
            match read {
                Ok(0) => {
                    drop(inbox);
                    self.end(&"the stream was closed");
                    return Poll::Pending;
                }
                Ok(_) => {}
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    match self.io.poll_readable(cx) {
                        Poll::Ready(Ok(())) => {}
                        Poll::Ready(Err(err)) => {
                            drop(inbox);
                            self.end(&err);
                            return Poll::Pending;
                        }
                        Poll::Pending => return Poll::Pending,
                    }
                }
                Err(err) => {
                    drop(inbox);
                    self.end(&err);
                    return Poll::Pending;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.local)
    }

    /// As a socket that may fragment: QUIC then keeps to its initial 1200
    /// bytes, and looks for no larger size, which the network on the other
    /// side of the relay would not carry (the tailnet's MTU is 1280).
    fn may_fragment(&self) -> bool {
        true
    }
}

/// A sender's wait for room in a relay's queue.
struct Room {
    relay: Arc<Relay>,
    waiting: Option<EventListener>,
}

impl fmt::Debug for Room {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Room").field("relay", &self.relay).finish()
    }
}

impl quinn::UdpPoller for Room {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        loop {
            if this.relay.has_room() {
                this.waiting = None;
                return Poll::Ready(Ok(()));
            }
            match &mut this.waiting {
                // Listening first, then looking again: room made in
                // between is not missed.
                None => this.waiting = Some(this.relay.room.listen()),
                Some(listener) => match Pin::new(listener).poll(cx) {
                    Poll::Ready(()) => this.waiting = None,
                    Poll::Pending => return Poll::Pending,
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same bytes are in `thinkterm-tailnet-engine`'s tests: the node's
    /// side of the stream reads and writes frames as these.
    #[test]
    fn frames_are_as_the_tailnet_holder_has_them() {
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
    fn a_frame_waits_for_all_of_itself() {
        let mut out = Vec::new();
        encode_frame("192.0.2.1:9".parse().unwrap(), &[7; 100], &mut out).unwrap();
        for cut in 0..out.len() {
            assert!(decode_frame(&out[..cut]).unwrap().is_none(), "{}", cut);
        }
        // Two in a row: the first, then the second.
        let first = out.clone();
        encode_frame("192.0.2.1:10".parse().unwrap(), b"x", &mut out).unwrap();
        let (_, _, used) = decode_frame(&out).unwrap().unwrap();
        assert_eq!(used, first.len());
        let (addr, datagram, _) = decode_frame(&out[used..]).unwrap().unwrap();
        assert_eq!(addr.port(), 10);
        assert_eq!(&out[used..][datagram], b"x");
    }

    #[test]
    fn what_is_not_a_frame_is_refused() {
        // No such family.
        assert!(decode_frame(&[0, 7, 5, 1, 2, 3, 4, 0, 1]).is_err());
        // Shorter than an IPv6 address and port.
        assert!(decode_frame(&[0, 5, 6, 1, 2, 3, 4]).is_err());
        // Empty.
        assert!(decode_frame(&[0, 0]).is_err());
        // Larger than any datagram, said before the rest is there.
        let len = (1 + 4 + 2 + MAX_DATAGRAM + 1) as u16;
        let mut big = len.to_be_bytes().to_vec();
        big.push(4);
        assert!(decode_frame(&big).is_err());
        // And not made.
        let mut out = Vec::new();
        assert!(encode_frame(
            "192.0.2.1:9".parse().unwrap(),
            &[0; MAX_DATAGRAM + 1],
            &mut out
        )
        .is_err());
        assert!(out.is_empty());
        assert!(encode_frame("192.0.2.1:9".parse().unwrap(), &[0; MAX_DATAGRAM], &mut out).is_ok());
    }
}
