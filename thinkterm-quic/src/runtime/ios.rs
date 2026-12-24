//! iOS can reclaim a UDP socket while the app is suspended. It can then
//! stay readable even though every receive fails. Quinn's smol adapter
//! retries every receive error internally, keeping the driver running.

use async_io::{Async, WritableOwned};
use quinn::udp::{RecvMeta, Transmit, UdpSocketState};
use std::future::Future;
use std::io::{self, IoSliceMut};
use std::net::{SocketAddr, UdpSocket};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{ready, Context, Poll};

#[derive(Debug)]
pub(super) struct Socket {
    io: Arc<Async<UdpSocket>>,
    state: UdpSocketState,
}

impl Socket {
    pub(super) fn new(socket: UdpSocket) -> io::Result<Self> {
        let state = UdpSocketState::new((&socket).into())?;
        let io = Arc::new(Async::new_nonblocking(socket)?);
        Ok(Self { io, state })
    }
}

// Confirm a dead descriptor with one more nonblocking receive. Re-arm
// readiness on ordinary UDP errors, including a spurious wakeup. An empty
// batch is distinct from a single datagram with a zero-length payload.
fn receive(mut recv: impl FnMut() -> io::Result<usize>) -> io::Result<Option<usize>> {
    let mut retry = true;
    loop {
        let error = match recv() {
            Ok(0) => io::ErrorKind::UnexpectedEof.into(),
            Ok(n) => return Ok(Some(n)),
            Err(e)
                if e.kind() == io::ErrorKind::NotConnected
                    || e.raw_os_error() == Some(rustix::io::Errno::BADF.raw_os_error()) =>
            {
                e
            }
            Err(_) => return Ok(None),
        };
        if !retry {
            // An error ends this endpoint's driver and wakes its connections.
            #[cfg(target_os = "ios")]
            crate::diagnostics::STOPPED_UDP.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Err(error);
        }
        retry = false;
    }
}

impl quinn::AsyncUdpSocket for Socket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn quinn::UdpPoller>> {
        Box::pin(Writer {
            io: Arc::clone(&self.io),
            waiting: None,
        })
    }

    fn try_send(&self, transmit: &Transmit<'_>) -> io::Result<()> {
        self.state.send(self.io.get_ref().into(), transmit)
    }

    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        loop {
            ready!(self.io.poll_readable(cx))?;
            if let Some(n) = receive(|| self.state.recv(self.io.get_ref().into(), bufs, meta))? {
                return Poll::Ready(Ok(n));
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.io.get_ref().local_addr()
    }

    fn may_fragment(&self) -> bool {
        self.state.may_fragment()
    }

    fn max_transmit_segments(&self) -> usize {
        self.state.max_gso_segments()
    }

    fn max_receive_segments(&self) -> usize {
        self.state.gro_segments()
    }
}

// Each blocked sender needs its own waker.
#[derive(Debug)]
struct Writer {
    io: Arc<Async<UdpSocket>>,
    waiting: Option<WritableOwned<UdpSocket>>,
}

impl quinn::UdpPoller for Writer {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let wait = this
            .waiting
            .get_or_insert_with(|| Arc::clone(&this.io).writable_owned());
        let result = ready!(Pin::new(wait).poll(cx));
        this.waiting = None;
        Poll::Ready(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quinn::AsyncUdpSocket;
    use std::future::poll_fn;
    use std::io::ErrorKind;
    use std::net::Ipv4Addr;
    use std::time::Duration;

    #[test]
    fn a_reclaimed_socket_stops_after_two_reads() {
        for code in [rustix::io::Errno::NOTCONN, rustix::io::Errno::BADF] {
            let mut attempts = 0;
            let error = receive(|| {
                attempts += 1;
                assert!(attempts <= 2);
                Err(io::Error::from_raw_os_error(code.raw_os_error()))
            })
            .unwrap_err();
            assert_eq!(error.raw_os_error(), Some(code.raw_os_error()));
            assert_eq!(attempts, 2);
        }
        assert_eq!(
            receive(|| Ok(0)).unwrap_err().kind(),
            ErrorKind::UnexpectedEof
        );
    }

    #[test]
    fn a_single_error_does_not_drop_the_endpoint_or_the_next_batch() {
        for kind in [
            ErrorKind::WouldBlock,
            ErrorKind::ConnectionReset,
            ErrorKind::Interrupted,
        ] {
            let mut ordinary = [Err(kind.into())].into_iter();
            assert_eq!(receive(|| ordinary.next().unwrap()).unwrap(), None);
            let mut reads = [Err(ErrorKind::NotConnected.into()), Err(kind.into())].into_iter();
            assert_eq!(receive(|| reads.next().unwrap()).unwrap(), None);
        }
        for first in [
            Err(ErrorKind::NotConnected.into()),
            Err(rustix::io::Errno::BADF.into()),
            Ok(0),
        ] {
            let mut reads = [first, Ok(2)].into_iter();
            assert_eq!(receive(|| reads.next().unwrap()).unwrap(), Some(2));
        }
    }

    #[test]
    fn loopback_preserves_udp_boundaries_and_reuses_write_pollers() {
        let socket =
            Arc::new(Socket::new(UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap()).unwrap());
        let addr = socket.local_addr().unwrap();
        let mut writer = socket.clone().create_io_poller();
        smol::block_on(smol::future::or(
            async {
                for contents in [&b""[..], b"next"] {
                    poll_fn(|cx| writer.as_mut().poll_writable(cx))
                        .await
                        .unwrap();
                    socket
                        .try_send(&Transmit {
                            destination: addr,
                            ecn: None,
                            contents,
                            segment_size: None,
                            src_ip: None,
                        })
                        .unwrap();
                    let mut buf = [0; 128];
                    let mut meta = [RecvMeta::default()];
                    let count = poll_fn(|cx| {
                        socket.poll_recv(cx, &mut [IoSliceMut::new(&mut buf)], &mut meta)
                    })
                    .await
                    .unwrap();
                    assert_eq!(count, 1);
                    assert_eq!(meta[0].addr, addr);
                    assert_eq!(&buf[..meta[0].len], contents);
                }
            },
            async {
                smol::Timer::after(Duration::from_secs(5)).await;
                panic!("UDP readiness stalled");
            },
        ));
    }
}
