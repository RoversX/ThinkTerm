//! A client's way to its server.

use crate::identity::Identity;
use crate::relay::Relay;
use crate::stream::{Heard, QuicStream};
use crate::tls::{client_config, peer_key, SERVER_NAME};
use crate::transport::{client_endpoint, client_endpoint_through};
use anyhow::Context as _;
use futures::future::{select_ok, BoxFuture, FutureExt};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// The most addresses one dial tries at once.
pub const DIAL_MAX_ADDRESSES: usize = 8;

/// How often a client looks whether the server has finished the
/// handshake.
const CONFIRM_POLL: Duration = Duration::from_millis(5);

/// A connection to a server, its key checked and the client's accepted.
#[derive(Clone)]
pub struct Dialed {
    connection: quinn::Connection,
    /// When something last arrived on its streams, from when it was made.
    heard: Arc<Heard>,
}

impl std::fmt::Debug for Dialed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dialed").finish_non_exhaustive()
    }
}

impl Dialed {
    /// A new stream to the server. The server hears of it with the first
    /// bytes written on it.
    pub async fn open_stream(&self) -> anyhow::Result<QuicStream> {
        let (send, recv) = self.connection.open_bi().await?;
        Ok(QuicStream::heard_by(
            self.connection.clone(),
            send,
            recv,
            Some(Arc::clone(&self.heard)),
        ))
    }

    pub fn remote_address(&self) -> SocketAddr {
        self.connection.remote_address()
    }

    /// The round trip to the server, as the connection last estimated it:
    /// from the handshake, at first.
    pub fn rtt(&self) -> Duration {
        self.connection.rtt()
    }

    /// RTT is for the current path. Quinn keeps packet counts for the
    /// whole connection, including paths used before a migration.
    pub fn path_metrics(&self) -> (Duration, u64, u64) {
        let path = self.connection.stats().path;
        (path.rtt, path.sent_packets, path.lost_packets)
    }

    /// Stream frames sent and acknowledgements received. A keepalive
    /// alone doesn't advance the stream.
    pub fn stream_progress(&self) -> (u64, u64) {
        let stats = self.connection.stats();
        (stats.frame_tx.stream, stats.frame_rx.acks)
    }

    /// When the server was last heard from on a stream, by the wall clock:
    /// at the latest, when the connection was made.
    pub fn last_heard(&self) -> Option<SystemTime> {
        self.heard.last()
    }

    /// How many datagrams have come from the server: one more than
    /// before says it is still there -- an acknowledgement of what was
    /// sent since counts, as does anything else.
    pub fn datagrams_in(&self) -> u64 {
        self.connection.stats().udp_rx.datagrams
    }

    /// Whether the connection is over: closed by either end, or lost.
    pub fn is_closed(&self) -> bool {
        self.connection.close_reason().is_some()
    }

    /// How the connection ended, once it has.
    pub fn close_reason(&self) -> Option<quinn::ConnectionError> {
        self.connection.close_reason()
    }

    /// Ends the connection now, and every stream on it.
    pub fn close(&self) {
        self.connection.close(0u32.into(), b"");
    }

    /// Once the connection is over, however it ended.
    pub async fn closed(&self) {
        self.connection.closed().await;
    }
}

/// Connects as `identity` to the server whose key is `server_key`, trying
/// every one of `addresses` at once and keeping the first to answer as
/// that server; each address is a way to the same server. Gives up after
/// `timeout`.
pub async fn dial(
    identity: &Identity,
    server_key: &[u8],
    addresses: &[SocketAddr],
    timeout: Duration,
) -> anyhow::Result<Dialed> {
    let config = client_config(identity, server_key)?;
    let mut addresses: Vec<SocketAddr> = addresses.iter().map(|a| unmapped(*a)).collect();
    dedup_in_order(&mut addresses);
    addresses.truncate(DIAL_MAX_ADDRESSES);
    anyhow::ensure!(!addresses.is_empty(), "no address to reach the server at");

    // One endpoint for each kind of address, made only when needed: a
    // machine without IPv6 cannot open an IPv6 socket.
    let (mut v4, mut v6) = (None, None);
    let mut attempts: Vec<BoxFuture<'static, anyhow::Result<quinn::Connection>>> = Vec::new();
    let mut last_error = None;
    for address in addresses {
        let slot = if address.is_ipv6() { &mut v6 } else { &mut v4 };
        if slot.is_none() {
            match client_endpoint(address.is_ipv6()) {
                Ok(endpoint) => *slot = Some(endpoint),
                Err(err) => {
                    log::debug!("QUIC: no socket for {address}: {err:#}");
                    last_error = Some(err);
                    continue;
                }
            }
        }
        let endpoint = slot.as_ref().expect("made just above");
        match endpoint.connect_with(config.clone(), address, SERVER_NAME) {
            Ok(connecting) => {
                let server_key = server_key.to_vec();
                attempts.push(
                    async move {
                        accepted(connecting, &server_key)
                            .await
                            .context("QUIC to server")
                    }
                    .boxed(),
                );
            }
            Err(err) => {
                log::debug!("QUIC: cannot try {address}: {err}");
                last_error = Some(anyhow::Error::new(err).context("QUIC to server"));
            }
        }
    }
    if attempts.is_empty() {
        return Err(last_error.unwrap_or_else(|| anyhow::anyhow!("no address to try")));
    }

    // The attempts still going when one wins are dropped, which closes
    // them.
    let connection = smol::future::or(
        async {
            select_ok(attempts)
                .await
                .map(|(connection, _rest)| connection)
        },
        async {
            smol::Timer::after(timeout).await;
            // Rounded: a caller's timeout is often what is left of its
            // deadline, to the nanosecond.
            Err(handshake_timeout(timeout))
        },
    )
    .await?;
    let heard = Arc::new(Heard::default());
    heard.now();
    Ok(Dialed { connection, heard })
}

/// Connects as `identity` to the server whose key is `server_key` at
/// `server`, its datagrams going through `relay` (see [`crate::relay`]),
/// and gives up after `timeout`. The connection ends with the relay: one
/// that ends takes nothing more, and the connection would otherwise only
/// find out by hearing nothing for as long as one may be quiet.
pub async fn dial_through(
    identity: &Identity,
    server_key: &[u8],
    relay: Arc<Relay>,
    server: SocketAddr,
    timeout: Duration,
) -> anyhow::Result<Dialed> {
    let config = client_config(identity, server_key)?;
    let endpoint = client_endpoint_through(Arc::clone(&relay))?;
    let connecting = endpoint
        .connect_with(config, server, SERVER_NAME)
        .context("QUIC to server through relay")?;
    let connection = smol::future::or(
        async {
            accepted(connecting, server_key)
                .await
                .context("QUIC to server through relay")
        },
        async {
            smol::Timer::after(timeout).await;
            Err(handshake_timeout(timeout))
        },
    )
    .await?;
    end_with(relay, connection.clone());
    let heard = Arc::new(Heard::default());
    heard.now();
    Ok(Dialed { connection, heard })
}

fn handshake_timeout(timeout: Duration) -> anyhow::Error {
    std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        format!("QUIC: no answer within {timeout:.1?}"),
    )
    .into()
}

/// Closes `connection` once `relay` ends, unless the connection ends
/// first.
pub fn end_with(relay: Arc<Relay>, connection: quinn::Connection) {
    crate::runtime::spawn(async move {
        let relay_ended = smol::future::or(
            async {
                relay.ended().await;
                true
            },
            async {
                connection.closed().await;
                false
            },
        )
        .await;
        if relay_ended {
            connection.close(crate::CLOSE_DONE.into(), b"the relay ended");
        }
    })
    .detach();
}

/// A server that answered with another key than the one it gave.
#[derive(Debug)]
pub(crate) struct OtherServer;

impl std::fmt::Display for OtherServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the server's key is not the one it gave over SSH")
    }
}

impl std::error::Error for OtherServer {}

/// Whether a failed [`dial`] heard back from where it went, and was turned
/// away or met another key: what the client was told to connect with is
/// no good any more. Otherwise nothing answered in time, which may only
/// mean the network is not up yet.
pub fn refused(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause.is::<OtherServer>()
            || cause
                .downcast_ref::<quinn::ConnectionError>()
                .is_some_and(|err| !matches!(err, quinn::ConnectionError::TimedOut))
    })
}

/// The connection `connecting` makes, once the server has accepted it.
///
/// The client is through its half of a TLS 1.3 handshake before the server
/// has checked the client's key: a server that refuses the key closes the
/// connection a round trip after the client thinks it is in. What says it
/// was accepted is the HANDSHAKE_DONE the server sends once it has checked
/// everything (RFC 9001 §4.1.2); quinn has no event for it, but counts the
/// frames it receives.
async fn accepted(
    connecting: quinn::Connecting,
    server_key: &[u8],
) -> anyhow::Result<quinn::Connection> {
    let connection = connecting.await?;
    // The handshake already refused any other key; this is the same check
    // made on what the connection says it ended up with.
    if peer_key(&connection).as_deref() != Some(server_key) {
        connection.close(0u32.into(), b"");
        return Err(OtherServer.into());
    }
    loop {
        if connection.stats().frame_rx.handshake_done > 0 {
            return Ok(connection);
        }
        let closed = smol::future::or(async { Some(connection.closed().await) }, async {
            smol::Timer::after(CONFIRM_POLL).await;
            None
        })
        .await;
        if let Some(reason) = closed {
            return Err(anyhow::Error::new(reason).context("the server refused the connection"));
        }
    }
}

/// An IPv4 address written as IPv6 (`::ffff:a.b.c.d`) as the IPv4 one it
/// is: it goes through the IPv4 endpoint, the IPv6 one being IPv6 only.
fn unmapped(address: SocketAddr) -> SocketAddr {
    match address {
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(v4.into(), v6.port()),
            None => address,
        },
        SocketAddr::V4(_) => address,
    }
}

fn dedup_in_order(addresses: &mut Vec<SocketAddr>) {
    let mut seen = std::collections::HashSet::new();
    addresses.retain(|address| seen.insert(*address));
}
