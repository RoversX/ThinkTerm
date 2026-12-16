//! A client and a server whose datagrams go through relays (see
//! `thinkterm_quic::relay`), joined by a stand-in for the tailnet's node:
//! two threads that hand each frame to the other side, from where it was
//! sent, as the node's network does. No network of any kind is opened.
#![cfg(unix)]

use futures::{AsyncReadExt, AsyncWriteExt};
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use thinkterm_quic::relay::{decode_frame, encode_frame};
use thinkterm_quic::{
    dial_through, peer_key, serve_through, server_config, spawn, Admitted, Endpoint, Identity,
    QuicStream, Relay,
};

const DIAL_TIMEOUT: Duration = Duration::from_secs(5);

fn client_addr() -> SocketAddr {
    "100.64.0.1:50000".parse().unwrap()
}

fn server_addr() -> SocketAddr {
    "100.64.0.2:60000".parse().unwrap()
}

/// Carries what `from` sends to `to_addr` over to `to`, as sent from
/// `from_addr`, until either stream ends; drops what goes anywhere else.
/// Stops reading while `paused`, as a node whose network holds up.
fn carry(
    mut from: UnixStream,
    mut to: UnixStream,
    from_addr: SocketAddr,
    to_addr: SocketAddr,
    paused: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            while paused.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(5));
            }
            match from.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
            let mut start = 0;
            while let Some((dest, datagram, used)) = decode_frame(&buf[start..]).unwrap() {
                if dest == to_addr {
                    let mut out = Vec::new();
                    encode_frame(from_addr, &buf[start..][datagram], &mut out).unwrap();
                    if to.write_all(&out).is_err() {
                        return;
                    }
                }
                start += used;
            }
            buf.drain(..start);
        }
        let _ = to.shutdown(Shutdown::Both);
    })
}

struct Joined {
    client: Arc<Relay>,
    server: Arc<Relay>,
    /// The stand-in's own ends of the two streams.
    node_client: UnixStream,
    paused: Arc<AtomicBool>,
}

fn join() -> Joined {
    let (client_end, node_client) = UnixStream::pair().unwrap();
    let (server_end, node_server) = UnixStream::pair().unwrap();
    let paused = Arc::new(AtomicBool::new(false));
    carry(
        node_client.try_clone().unwrap(),
        node_server.try_clone().unwrap(),
        client_addr(),
        server_addr(),
        Arc::clone(&paused),
    );
    carry(
        node_server,
        node_client.try_clone().unwrap(),
        server_addr(),
        client_addr(),
        Arc::new(AtomicBool::new(false)),
    );
    Joined {
        client: Relay::start(OwnedFd::from(client_end), client_addr(), Some(server_addr()))
            .unwrap(),
        server: Relay::start(OwnedFd::from(server_end), server_addr(), None).unwrap(),
        node_client,
        paused,
    }
}

struct Server {
    identity: Identity,
    admitted: Arc<Admitted>,
    _endpoint: Endpoint,
    /// Where each client that got in came from.
    from: smol::channel::Receiver<SocketAddr>,
    _accepting: smol::Task<()>,
}

/// A server that sends back whatever each stream sends it.
fn echo_server(relay: Arc<Relay>) -> Server {
    let identity = Identity::generate().unwrap();
    let admitted = Arc::new(Admitted::new(Duration::from_secs(60)));
    let config = server_config(&identity, Arc::clone(&admitted)).unwrap();
    let endpoint = serve_through(relay, config).unwrap();
    let (from_tx, from) = smol::channel::unbounded();
    let accepting = spawn({
        let endpoint = endpoint.clone();
        async move {
            while let Some(incoming) = endpoint.accept().await {
                let from_tx = from_tx.clone();
                spawn(async move {
                    let Ok(connection) = incoming.await else {
                        return;
                    };
                    assert!(peer_key(&connection).is_some());
                    let _ = from_tx.send(connection.remote_address()).await;
                    while let Ok((send, recv)) = connection.accept_bi().await {
                        let mut stream = QuicStream::new(connection.clone(), send, recv);
                        spawn(async move {
                            let mut buf = vec![0u8; 64 * 1024];
                            loop {
                                match stream.read(&mut buf).await {
                                    Ok(0) | Err(_) => break,
                                    Ok(n) => {
                                        if stream.write_all(&buf[..n]).await.is_err() {
                                            break;
                                        }
                                    }
                                }
                            }
                            let _ = stream.close().await;
                        })
                        .detach();
                    }
                })
                .detach();
            }
        }
    });
    Server {
        identity,
        admitted,
        _endpoint: endpoint,
        from,
        _accepting: accepting,
    }
}

#[test]
fn bytes_go_through_relays_and_the_server_sees_where_the_client_is() {
    smol::block_on(async {
        let joined = join();
        let server = echo_server(Arc::clone(&joined.server));
        let client = Identity::generate().unwrap();
        server.admitted.admit(client.public_key()).unwrap();
        let dialed = dial_through(
            &client,
            server.identity.public_key(),
            Arc::clone(&joined.client),
            server_addr(),
            DIAL_TIMEOUT,
        )
        .await
        .unwrap();
        assert_eq!(dialed.remote_address(), server_addr());
        assert_eq!(server.from.recv().await.unwrap(), client_addr());

        // More than the relays queue, both ways at once: what does not fit
        // waits for room rather than being lost or held without bound.
        let stream = dialed.open_stream().await.unwrap();
        let sent: Vec<u8> = (0..3 * 1024 * 1024u32).map(|n| (n % 251) as u8).collect();
        let (mut reader, mut writer) = stream.split();
        let write = async {
            writer.write_all(&sent).await.unwrap();
            writer.flush().await.unwrap();
        };
        let read = async {
            let mut got = vec![0u8; sent.len()];
            reader.read_exact(&mut got).await.unwrap();
            got
        };
        let ((), got) = futures::join!(write, read);
        assert!(got == sent, "the bytes came back changed");
    });
}

#[test]
fn a_node_that_holds_up_for_a_while_loses_nothing() {
    smol::block_on(async {
        let joined = join();
        let server = echo_server(Arc::clone(&joined.server));
        let client = Identity::generate().unwrap();
        server.admitted.admit(client.public_key()).unwrap();
        let dialed = dial_through(
            &client,
            server.identity.public_key(),
            Arc::clone(&joined.client),
            server_addr(),
            DIAL_TIMEOUT,
        )
        .await
        .unwrap();
        let stream = dialed.open_stream().await.unwrap();
        // The node stops taking the client's datagrams: its stream fills,
        // then the relay's queue, and QUIC waits.
        joined.paused.store(true, Ordering::Release);
        let sent: Vec<u8> = (0..1024 * 1024u32).map(|n| (n % 241) as u8).collect();
        let (mut reader, mut writer) = stream.split();
        let pause = async {
            smol::Timer::after(Duration::from_secs(2)).await;
            joined.paused.store(false, Ordering::Release);
        };
        let write = async {
            writer.write_all(&sent).await.unwrap();
            writer.flush().await.unwrap();
        };
        let read = async {
            let mut got = vec![0u8; sent.len()];
            reader.read_exact(&mut got).await.unwrap();
            got
        };
        let ((), (), got) = futures::join!(pause, write, read);
        assert!(got == sent, "the bytes came back changed");
        assert!(!dialed.is_closed());
    });
}

#[test]
fn a_relay_that_ends_closes_the_connection_at_once() {
    smol::block_on(async {
        let joined = join();
        let server = echo_server(Arc::clone(&joined.server));
        let client = Identity::generate().unwrap();
        server.admitted.admit(client.public_key()).unwrap();
        let dialed = dial_through(
            &client,
            server.identity.public_key(),
            Arc::clone(&joined.client),
            server_addr(),
            DIAL_TIMEOUT,
        )
        .await
        .unwrap();
        // The client's node goes: its end of the stream closes.
        let started = Instant::now();
        joined.node_client.shutdown(Shutdown::Both).unwrap();
        let closed = smol::future::or(
            async {
                dialed.closed().await;
                true
            },
            async {
                smol::Timer::after(Duration::from_secs(5)).await;
                false
            },
        )
        .await;
        assert!(closed, "the connection outlived its relay");
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(joined.client.is_over());
        assert!(matches!(
            dialed.close_reason(),
            Some(thinkterm_quic::ConnectionError::LocallyClosed)
        ));
    });
}

#[test]
fn a_client_relay_takes_nothing_from_anyone_but_its_server() {
    smol::block_on(async {
        let (client_end, mut node) = UnixStream::pair().unwrap();
        let relay =
            Relay::start(OwnedFd::from(client_end), client_addr(), Some(server_addr())).unwrap();
        let mut frames = Vec::new();
        // From another machine, then from the server.
        encode_frame("100.64.0.9:60000".parse().unwrap(), b"stranger", &mut frames).unwrap();
        encode_frame(server_addr(), b"server", &mut frames).unwrap();
        node.write_all(&frames).unwrap();
        let mut buf = [0u8; 64];
        let mut meta = [quinn::udp::RecvMeta::default()];
        let got = futures::future::poll_fn(|cx| {
            let mut bufs = [std::io::IoSliceMut::new(&mut buf)];
            quinn::AsyncUdpSocket::poll_recv(&*relay, cx, &mut bufs, &mut meta)
        })
        .await
        .unwrap();
        assert_eq!(got, 1);
        assert_eq!(meta[0].addr, server_addr());
        assert_eq!(&buf[..meta[0].len], b"server");
        assert_eq!(meta[0].dst_ip, Some(client_addr().ip()));
    });
}
