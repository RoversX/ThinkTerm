//! One stream of a QUIC connection, as the mux connection reads and writes
//! it.

use futures::{AsyncRead, AsyncWrite};
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{ready, Context, Poll};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The most a wait for readability takes off the stream: the start of
/// what arrived, the rest left there for the read that follows.
const EARLY: usize = 4 * 1024;

/// When something last arrived on a connection's streams, by the wall
/// clock, to the second. A machine asleep hears nothing, and the clocks
/// that time the connection itself may not count its sleep; what the
/// other end keeps for it is counted by the other end's clock.
#[derive(Debug, Default)]
pub struct Heard(AtomicU64);

impl Heard {
    pub(crate) fn now(&self) {
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_secs());
        self.0.store(secs, Ordering::Relaxed);
    }

    /// None until something has arrived.
    pub fn last(&self) -> Option<SystemTime> {
        match self.0.load(Ordering::Relaxed) {
            0 => None,
            secs => Some(UNIX_EPOCH + Duration::from_secs(secs)),
        }
    }
}

/// A bidirectional stream, holding its connection open while it lives.
pub struct QuicStream {
    send: quinn::SendStream,
    recv: Mutex<Received>,
    connection: quinn::Connection,
}

struct Received {
    stream: quinn::RecvStream,
    /// What a wait for readability took off the stream, ahead of what is
    /// still in it, and how much of it has been read since.
    early: Vec<u8>,
    taken: usize,
    /// How the stream ended, once it has: finished, or an error, given
    /// again to every read after.
    end: Option<Result<(), quinn::ReadError>>,
    /// Told whenever something arrives, where somebody keeps count.
    heard: Option<Arc<Heard>>,
}

impl QuicStream {
    pub fn new(
        connection: quinn::Connection,
        send: quinn::SendStream,
        recv: quinn::RecvStream,
    ) -> Self {
        Self::heard_by(connection, send, recv, None)
    }

    /// A stream that tells `heard` whenever something arrives on it.
    pub(crate) fn heard_by(
        connection: quinn::Connection,
        send: quinn::SendStream,
        recv: quinn::RecvStream,
        heard: Option<Arc<Heard>>,
    ) -> Self {
        Self {
            send,
            recv: Mutex::new(Received {
                stream: recv,
                early: Vec::new(),
                taken: 0,
                end: None,
                heard,
            }),
            connection,
        }
    }

    pub fn remote_address(&self) -> SocketAddr {
        self.connection.remote_address()
    }

    /// Resolves once a read would return at least one byte, the end of the
    /// stream, or an error; never while nothing has arrived. Dropping it
    /// before then loses nothing.
    pub fn readable(&self) -> impl Future<Output = io::Result<()>> + Send + '_ {
        // Only the receiving half is captured, so the future is Send
        // whatever the rest is.
        let recv = &self.recv;
        std::future::poll_fn(move |cx| {
            let mut recv = recv.lock().unwrap_or_else(PoisonError::into_inner);
            recv.poll_readable(cx).map(Ok)
        })
    }
}

impl Received {
    fn poll_readable(&mut self, cx: &mut Context<'_>) -> Poll<()> {
        if self.taken < self.early.len() || self.end.is_some() {
            return Poll::Ready(());
        }
        let mut chunk = [0u8; EARLY];
        let result = ready!(self.stream.poll_read(cx, &mut chunk));
        self.early.clear();
        self.taken = 0;
        if let Ok(n) = self.note(result) {
            self.early.extend_from_slice(&chunk[..n]);
        }
        Poll::Ready(())
    }

    fn poll_read(&mut self, cx: &mut Context<'_>, buf: &mut [u8]) -> Poll<io::Result<usize>> {
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let early = &self.early[self.taken..];
        if !early.is_empty() {
            let n = early.len().min(buf.len());
            buf[..n].copy_from_slice(&early[..n]);
            self.taken += n;
            if self.taken == self.early.len() {
                self.early.clear();
                self.taken = 0;
            }
            return Poll::Ready(Ok(n));
        }
        if let Some(end) = &self.end {
            return Poll::Ready(end.clone().map(|()| 0).map_err(io::Error::from));
        }
        let result = ready!(self.stream.poll_read(cx, buf));
        Poll::Ready(self.note(result))
    }

    /// Keeps the end of the stream, when `result` is it. A connection
    /// closed on purpose, by either end, ends its streams as a socket's
    /// close does: with no more to read.
    fn note(&mut self, result: Result<usize, quinn::ReadError>) -> io::Result<usize> {
        match result {
            Ok(0) => {
                self.end = Some(Ok(()));
                Ok(0)
            }
            Ok(n) => {
                if let Some(heard) = &self.heard {
                    heard.now();
                }
                Ok(n)
            }
            Err(quinn::ReadError::ConnectionLost(err)) if closed_on_purpose(&err) => {
                self.end = Some(Ok(()));
                Ok(0)
            }
            Err(err) => {
                self.end = Some(Err(err.clone()));
                Err(err.into())
            }
        }
    }
}

/// Whether the connection was closed by one of its ends rather than lost.
fn closed_on_purpose(err: &quinn::ConnectionError) -> bool {
    matches!(
        err,
        quinn::ConnectionError::ApplicationClosed(_) | quinn::ConnectionError::LocallyClosed
    )
}

impl AsyncRead for QuicStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        self.get_mut()
            .recv
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .poll_read(cx, buf)
    }
}

impl AsyncWrite for QuicStream {
    /// A reader that went away, by closing its end of the stream or the
    /// connection, is a broken pipe, as it is on a socket.
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let written = ready!(quinn::SendStream::poll_write(
            Pin::new(&mut self.get_mut().send),
            cx,
            buf
        ));
        Poll::Ready(written.map_err(|err| match err {
            quinn::WriteError::Stopped(_) => io::Error::new(io::ErrorKind::BrokenPipe, err),
            quinn::WriteError::ConnectionLost(ref lost) if closed_on_purpose(lost) => {
                io::Error::new(io::ErrorKind::BrokenPipe, err)
            }
            err => err.into(),
        }))
    }

    /// Nothing to do: what is written is sent as soon as the connection
    /// may send it.
    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    /// Finishes the stream: the other end reads what was written, then
    /// its end. A stream finished or reset already has nothing to finish.
    fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let _ = self.get_mut().send.finish();
        Poll::Ready(Ok(()))
    }
}

impl std::fmt::Debug for QuicStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuicStream")
            .field("id", &self.send.id())
            .field("remote", &self.connection.remote_address())
            .finish()
    }
}
