//! Commands for UDP sockets.

use alloc::sync::Arc;
use core::{
    fmt::{Debug, Formatter},
    net::{IpAddr, SocketAddr},
    num::NonZeroUsize,
    ops::RangeInclusive,
};

use bytes::Bytes;
use smoltcp::iface::SocketHandle;

use crate::netcore::{HasChannel, command};

/// ThinkTerm (UDP lifetime): the reply owns the socket until the caller
/// takes it. Cancelling a completed bind must release its port too.
pub struct Binding {
    pub(crate) handle: SocketHandle,
    pub(crate) closes: flume::Sender<SocketHandle>,
    pub(crate) wake: command::Channel,
    pub(crate) live: Option<Arc<()>>,
}

impl Drop for Binding {
    fn drop(&mut self) {
        // Invalidate replies before the stack can recycle the port.
        drop(self.live.take());
        // One entry per socket, independent of the bounded command queue.
        // Only the wakeup is best effort. A full queue already wakes the
        // stack, which drains closes after commands and before every bind.
        if self.closes.send(self.handle).is_ok() {
            let _ = self.wake.request_nonblocking(None, Command::Reap);
        }
    }
}

/// Commands driving UDP sockets.
pub enum Command {
    /// Bind a new socket to the given endpoint.
    Bind {
        /// The endpoint to bind to.
        ///
        /// The port on this endpoint may not be unspecified.
        endpoint: SocketAddr,
    },

    /// ThinkTerm (UDP lifetime): select and bind a free port atomically.
    BindIn {
        /// A local address of the node.
        ip: IpAddr,
        /// Inclusive range of allowed ports.
        ports: RangeInclusive<u16>,
        /// Where in the range to start searching, wrapping at its end.
        offset: u32,
        /// Only an outbound client may receive replies from this peer.
        remote: Option<SocketAddr>,
    },

    /// Send a message to the given endpoint.
    Send {
        /// The endpoint to send the message to.
        endpoint: SocketAddr,
        /// The message payload.
        buf: Bytes,
    },

    /// Receive a packet incoming on the socket.
    Recv {
        /// If `Some`, limit the length of the received packet to at most the contained
        /// value.
        ///
        /// If the actual received length of the packet was longer, this may lead to
        /// payload truncation, indicated by the presence of the
        /// [`Response::RecvFrom::truncated`] field.
        ///
        /// For use in emulating an API like `recv_from(&mut [u8])`, where the caller
        /// supplies the buffer.
        max_len: Option<NonZeroUsize>,
    },

    /// Wake the stack to reclaim dropped bindings.
    Reap,
}

impl Debug for Command {
    fn fmt(&self, f: &mut Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Bind { endpoint } => f.debug_struct("Bind").field("endpoint", endpoint).finish(),
            Self::BindIn {
                ip, ports, remote, ..
            } => f
                .debug_struct("BindIn")
                .field("ip", ip)
                .field("ports", ports)
                .field("remote", remote)
                .finish(),
            Self::Send { endpoint, buf } => f
                .debug_struct("Send")
                .field("endpoint", endpoint)
                .field("buf_len", &buf.len())
                .finish(),
            Self::Recv { max_len } => f.debug_struct("Recv").field("max_len", max_len).finish(),
            Self::Reap => f.debug_struct("Reap").finish(),
        }
    }
}

impl From<Command> for command::Command {
    fn from(value: Command) -> Self {
        command::Command::Udp(value)
    }
}

/// UDP response messages.
pub enum Response {
    /// Socket was bound successfully.
    Bound {
        /// The bound socket's handle.
        handle: SocketHandle,
        /// The local endpoint to which the socket was bound.
        local: SocketAddr,
        /// ThinkTerm (UDP lifetime): ownership transfers with the reply.
        binding: Binding,
    },
    /// A packet was received.
    RecvFrom {
        /// The remote address that sent the packet.
        remote: SocketAddr,

        /// The packet payload.
        buf: Bytes,

        /// If present, indicates that the packet held more data than is in the `buf` field,
        /// which was truncated because [`Command::Recv::max_len`] was set.
        ///
        /// The contained value is the original length of the packet before truncation.
        truncated: Option<usize>,
    },
}

impl From<Response> for command::Response {
    fn from(value: Response) -> Self {
        Self::Udp(value)
    }
}

impl Debug for Response {
    fn fmt(&self, f: &mut Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Bound { handle, local, .. } => f
                .debug_struct("Bound")
                .field("handle", handle)
                .field("local", local)
                .finish(),
            Self::RecvFrom {
                remote,
                buf,
                truncated,
            } => f
                .debug_struct("RecvFrom")
                .field("remote", remote)
                .field("buf_len", &buf.len())
                .field("truncated", truncated)
                .finish(),
        }
    }
}
