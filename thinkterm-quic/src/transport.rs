//! QUIC's own settings, and the sockets.

use crate::relay::Relay;
use crate::runtime::QuicRuntime;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;

/// How long a connection may hear nothing before it is given up: the
/// mux connection's own keepalive gives up on a silent server after about
/// as long (15 s quiet, then 15 s for the answer).
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// How often a quiet connection says it is there, keeping the NAT
/// bindings on the way open: many forget a UDP flow after 30 seconds.
const KEEP_ALIVE: Duration = Duration::from_secs(10);

/// Streams a client may have open at once: the terminals' connection and
/// the plugin link beside it, with room for a reconnect's overlap.
const MAX_STREAMS: u32 = 8;

/// What one stream may have in flight unread, and all of a connection's
/// together: enough for a large picture over a long, fast path, and a
/// bound on what one client can make the other end hold.
const STREAM_WINDOW: u32 = 4 * 1024 * 1024;
const CONNECTION_WINDOW: u32 = 4 * STREAM_WINDOW;

/// Connection attempts a server holds before it has answered them, and
/// what they may send meanwhile: a handful of clients, and no 0-RTT.
const MAX_INCOMING: usize = 16;
const INCOMING_BUFFER: u64 = 64 * 1024;
const INCOMING_BUFFER_TOTAL: u64 = 1024 * 1024;

/// QUIC version 1 (RFC 9000), and no other.
const QUIC_V1: u32 = 1;

fn settings() -> quinn::TransportConfig {
    let mut config = quinn::TransportConfig::default();
    config
        .max_concurrent_bidi_streams(MAX_STREAMS.into())
        .max_concurrent_uni_streams(0u32.into())
        .max_idle_timeout(Some(
            quinn::IdleTimeout::try_from(IDLE_TIMEOUT).expect("thirty seconds fits"),
        ))
        .keep_alive_interval(Some(KEEP_ALIVE))
        .stream_receive_window(STREAM_WINDOW.into())
        .receive_window(CONNECTION_WINDOW.into())
        .send_window(u64::from(CONNECTION_WINDOW))
        .datagram_receive_buffer_size(None);
    config
}

pub(crate) fn transport() -> Arc<quinn::TransportConfig> {
    Arc::new(settings())
}

/// A client's: as `transport`, sending one datagram at a time. A client
/// sends little (keys, acknowledgements), so segmentation offload buys it
/// nothing, and some network drivers cannot do it: Linux says so only by
/// failing the send (EIO), as the Android emulator's network does. That
/// send is the first flight, which the post-quantum key share makes two
/// datagrams, and it is then lost until sent again a second later, on
/// every dial: each has a socket of its own.
pub(crate) fn client_transport() -> Arc<quinn::TransportConfig> {
    let mut config = settings();
    config.enable_segmentation_offload(false);
    Arc::new(config)
}

fn endpoint_config() -> quinn::EndpointConfig {
    let mut config = quinn::EndpointConfig::default();
    config.supported_versions(vec![QUIC_V1]);
    config
}

/// The rest of a server's settings, beside its TLS.
pub(crate) fn serve(config: &mut quinn::ServerConfig) {
    let mut tokens = quinn::ValidationTokenConfig::default();
    // No NEW_TOKEN: an address is proven with a Retry when one is asked
    // for, and nothing is kept to check a token against later.
    tokens.sent(0).log(Arc::new(quinn::NoneTokenLog));
    config
        .transport_config(transport())
        .validation_token_config(tokens)
        .max_incoming(MAX_INCOMING)
        .incoming_buffer_size(INCOMING_BUFFER)
        .incoming_buffer_size_total(INCOMING_BUFFER_TOTAL)
        // A laptop that changes network keeps its connection.
        .migration(true);
}

/// A server endpoint on `ip`, at the first port of `ports` that is free,
/// and that port.
pub fn bind_server(
    ip: IpAddr,
    ports: RangeInclusive<u16>,
    config: quinn::ServerConfig,
) -> anyhow::Result<(quinn::Endpoint, u16)> {
    let mut last_error = None;
    let mut bound = None;
    for port in ports.clone() {
        match UdpSocket::bind(SocketAddr::new(ip, port)) {
            Ok(socket) => {
                bound = Some((socket, port));
                break;
            }
            // Taken by another program, or kept from programs -- Windows
            // reserves ranges of ports for Hyper-V and the like, and
            // turns them down as not permitted -- so the next may be free.
            // Anything else would be the same for every port.
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::AddrInUse | std::io::ErrorKind::PermissionDenied
                ) =>
            {
                last_error = Some(err)
            }
            Err(err) => {
                return Err(
                    anyhow::Error::new(err).context(format!("opening a UDP port for QUIC on {ip}"))
                );
            }
        }
    }
    let Some((socket, port)) = bound else {
        return Err(match last_error {
            Some(err) => anyhow::Error::new(err).context(format!(
                "no UDP port free for QUIC on {ip} in {}-{}",
                ports.start(),
                ports.end()
            )),
            None => anyhow::anyhow!("no UDP ports to open for QUIC"),
        });
    };
    // Port 0 asks the system for one: the port is the one it picked.
    let port = match port {
        0 => socket.local_addr()?.port(),
        port => port,
    };
    let endpoint = quinn::Endpoint::new(
        endpoint_config(),
        Some(config),
        socket,
        Arc::new(QuicRuntime),
    )?;
    Ok((endpoint, port))
}

/// A client endpoint, for IPv6 addresses or for IPv4 ones, on a port the
/// system picks.
pub(crate) fn client_endpoint(ipv6: bool) -> anyhow::Result<quinn::Endpoint> {
    let any: IpAddr = if ipv6 {
        std::net::Ipv6Addr::UNSPECIFIED.into()
    } else {
        std::net::Ipv4Addr::UNSPECIFIED.into()
    };
    let socket = socket2::Socket::new(
        socket2::Domain::for_address(SocketAddr::new(any, 0)),
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    )?;
    if ipv6 {
        // IPv6 only: IPv4 addresses get an endpoint of their own, which
        // works the same everywhere, where a dual-stack socket does not.
        socket.set_only_v6(true)?;
    }
    socket.bind(&SocketAddr::new(any, 0).into())?;
    Ok(quinn::Endpoint::new(
        endpoint_config(),
        None,
        socket.into(),
        Arc::new(QuicRuntime),
    )?)
}

/// A server endpoint whose datagrams go through `relay`, at the address
/// the relay sends them from: a network another process carries (see
/// [`crate::relay`]).
pub fn serve_through(
    relay: Arc<Relay>,
    config: quinn::ServerConfig,
) -> anyhow::Result<quinn::Endpoint> {
    Ok(quinn::Endpoint::new_with_abstract_socket(
        endpoint_config(),
        Some(config),
        relay,
        Arc::new(QuicRuntime),
    )?)
}

/// A client endpoint whose datagrams go through `relay`.
pub(crate) fn client_endpoint_through(relay: Arc<Relay>) -> anyhow::Result<quinn::Endpoint> {
    Ok(quinn::Endpoint::new_with_abstract_socket(
        endpoint_config(),
        None,
        relay,
        Arc::new(QuicRuntime),
    )?)
}
