//! A client and a server over the loopback address.
//!
//! These open UDP sockets: run them in a network namespace of their own.

use futures::{AsyncReadExt, AsyncWriteExt};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use thinkterm_quic::{
    bind_server, dial, peer_key, server_config, spawn, Admitted, Endpoint, Identity, QuicStream,
};

const PORTS: std::ops::RangeInclusive<u16> = 47000..=47999;
const DIAL_TIMEOUT: Duration = Duration::from_secs(5);

struct Server {
    identity: Identity,
    admitted: Arc<Admitted>,
    endpoint: Endpoint,
    address: SocketAddr,
    /// The keys of the clients that got in, in order.
    seen: smol::channel::Receiver<Vec<u8>>,
    _accepting: smol::Task<()>,
}

/// A server that sends back whatever each stream sends it.
fn echo_server(lifetime: Duration) -> Server {
    let identity = Identity::generate().unwrap();
    let admitted = Arc::new(Admitted::new(lifetime));
    let config = server_config(&identity, Arc::clone(&admitted)).unwrap();
    let (endpoint, port) = bind_server(Ipv4Addr::LOCALHOST.into(), PORTS, config).unwrap();
    let (seen_tx, seen) = smol::channel::unbounded();
    let accepting = spawn({
        let endpoint = endpoint.clone();
        async move {
            while let Some(incoming) = endpoint.accept().await {
                let seen_tx = seen_tx.clone();
                spawn(async move {
                    let Ok(connection) = incoming.await else {
                        return;
                    };
                    let _ = seen_tx.send(peer_key(&connection).unwrap()).await;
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
        address: SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port),
        endpoint,
        seen,
        _accepting: accepting,
    }
}

fn admitted_client(server: &Server) -> Identity {
    let client = Identity::generate().unwrap();
    server.admitted.admit(client.public_key()).unwrap();
    client
}

#[test]
fn an_admitted_client_gets_through_and_its_bytes_come_back() {
    smol::block_on(async {
        let server = echo_server(Duration::from_secs(60));
        let client = admitted_client(&server);
        let dialed = dial(
            &client,
            server.identity.public_key(),
            &[server.address],
            DIAL_TIMEOUT,
        )
        .await
        .unwrap();
        let mut stream = dialed.open_stream().await.unwrap();
        stream.write_all(b"hello over quic").await.unwrap();
        let mut back = [0u8; 15];
        stream.read_exact(&mut back).await.unwrap();
        assert_eq!(&back, b"hello over quic");
        assert_eq!(server.seen.recv().await.unwrap(), client.public_key());
        assert_eq!(dialed.remote_address(), server.address);
        // The endpoint is available to the client but stays out of logs.
        assert_eq!(format!("{dialed:?}"), "Dialed { .. }");
        assert!(!format!("{stream:?}").contains(&server.address.ip().to_string()));
        assert_eq!(format!("{:?}", server.admitted), "Admitted { .. }");
    });
}

#[test]
fn a_client_refuses_a_server_with_another_key() {
    smol::block_on(async {
        let server = echo_server(Duration::from_secs(60));
        let client = admitted_client(&server);
        let impostor = Identity::generate().unwrap();
        let err = dial(
            &client,
            impostor.public_key(),
            &[server.address],
            DIAL_TIMEOUT,
        )
        .await
        .unwrap_err();
        assert!(format!("{err:#}").contains("QUIC to"), "{err:#}");
        assert!(!format!("{err:#}").contains(&server.address.to_string()));
        // Heard back from, and not the server it was told of.
        assert!(thinkterm_quic::refused(&err), "{err:#}");
        assert!(server.seen.is_empty());
    });
}

#[test]
fn a_client_the_server_did_not_admit_is_refused_and_told_so() {
    smol::block_on(async {
        let server = echo_server(Duration::from_secs(60));
        let stranger = Identity::generate().unwrap();
        let started = std::time::Instant::now();
        let err = dial(
            &stranger,
            server.identity.public_key(),
            &[server.address],
            DIAL_TIMEOUT,
        )
        .await
        .unwrap_err();
        // Told, not left to time out.
        assert!(started.elapsed() < DIAL_TIMEOUT, "{err:#}");
        assert!(format!("{err:#}").contains("refused"), "{err:#}");
        assert!(thinkterm_quic::refused(&err), "{err:#}");
        assert!(server.seen.is_empty());
    });
}

#[test]
fn a_client_whose_key_expired_is_refused() {
    smol::block_on(async {
        // Nothing stays admitted for any time at all.
        let server = echo_server(Duration::ZERO);
        let client = admitted_client(&server);
        assert!(dial(
            &client,
            server.identity.public_key(),
            &[server.address],
            DIAL_TIMEOUT
        )
        .await
        .is_err());
    });
}

#[test]
fn a_client_forgotten_while_connected_can_go_on_but_not_come_back() {
    smol::block_on(async {
        let server = echo_server(Duration::from_secs(60));
        let client = admitted_client(&server);
        let addresses = [server.address];
        let dial_it = || {
            dial(
                &client,
                server.identity.public_key(),
                &addresses,
                DIAL_TIMEOUT,
            )
        };
        let dialed = dial_it().await.unwrap();
        server.admitted.clear();
        // The connection that is up stays up: the mux server closes it
        // itself when it means to.
        let mut stream = dialed.open_stream().await.unwrap();
        stream.write_all(b"x").await.unwrap();
        let mut back = [0u8; 1];
        stream.read_exact(&mut back).await.unwrap();
        // A new one is refused.
        assert!(dial_it().await.is_err());
    });
}

#[test]
fn the_first_address_to_answer_wins_and_one_that_does_not_is_left() {
    smol::block_on(async {
        let server = echo_server(Duration::from_secs(60));
        let client = admitted_client(&server);
        // A port nothing listens on, before the right one.
        let silent = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let nowhere = silent.local_addr().unwrap();
        let dialed = dial(
            &client,
            server.identity.public_key(),
            &[nowhere, server.address],
            DIAL_TIMEOUT,
        )
        .await
        .unwrap();
        assert_eq!(dialed.remote_address(), server.address);
    });
}

#[test]
fn nothing_answering_gives_up_in_time() {
    smol::block_on(async {
        let client = Identity::generate().unwrap();
        let server = Identity::generate().unwrap();
        let silent = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let started = std::time::Instant::now();
        // As what is left of a deadline would be: not a round number.
        let timeout = Duration::from_nanos(299_999_867);
        let err = dial(
            &client,
            server.public_key(),
            &[silent.local_addr().unwrap()],
            timeout,
        )
        .await
        .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(2), "{err:#}");
        // Not turned away: maybe only not there yet.
        assert!(!thinkterm_quic::refused(&err), "{err:#}");
        assert_eq!(format!("{err:#}"), "QUIC: no answer within 300.0ms");
        assert_eq!(thinkterm_quic::diagnostics::failure_kind(&err), "timed out");
    });
}

#[test]
fn a_large_transfer_arrives_whole_and_in_order() {
    smol::block_on(async {
        let server = echo_server(Duration::from_secs(60));
        let client = admitted_client(&server);
        let dialed = dial(
            &client,
            server.identity.public_key(),
            &[server.address],
            DIAL_TIMEOUT,
        )
        .await
        .unwrap();
        let stream = dialed.open_stream().await.unwrap();
        // More than one stream's window, and all of a connection's.
        let sent: Vec<u8> = (0..20 * 1024 * 1024u32).map(|n| (n % 251) as u8).collect();
        let (mut reader, mut writer) = stream.split();
        let writing = {
            let sent = sent.clone();
            spawn(async move {
                writer.write_all(&sent).await.unwrap();
                writer.close().await.unwrap();
            })
        };
        let mut back = Vec::new();
        reader.read_to_end(&mut back).await.unwrap();
        writing.await;
        assert!(
            back == sent,
            "{} bytes came back of {}",
            back.len(),
            sent.len()
        );
    });
}

#[test]
fn waiting_for_bytes_waits_and_drops_nothing() {
    smol::block_on(async {
        let server = echo_server(Duration::from_secs(60));
        let client = admitted_client(&server);
        let dialed = dial(
            &client,
            server.identity.public_key(),
            &[server.address],
            DIAL_TIMEOUT,
        )
        .await
        .unwrap();
        let mut stream = dialed.open_stream().await.unwrap();

        // Nothing has been sent, so nothing to read.
        let waited = smol::future::or(
            async {
                stream.readable().await.unwrap();
                true
            },
            async {
                smol::Timer::after(Duration::from_millis(200)).await;
                false
            },
        )
        .await;
        assert!(!waited);

        // Larger than what one wait takes off the stream.
        let sent: Vec<u8> = (0..10_000u32).map(|n| n as u8).collect();
        stream.write_all(&sent).await.unwrap();
        stream.readable().await.unwrap();
        // Waiting again, with the bytes already there, is at once.
        stream.readable().await.unwrap();
        let mut back = vec![0u8; sent.len()];
        stream.read_exact(&mut back).await.unwrap();
        assert_eq!(back, sent);

        // The end of the stream counts as something to read.
        stream.close().await.unwrap();
        stream.readable().await.unwrap();
        let mut rest = Vec::new();
        assert_eq!(stream.read_to_end(&mut rest).await.unwrap(), 0);
        stream.readable().await.unwrap();
    });
}

#[test]
fn another_stream_rides_the_same_connection() {
    smol::block_on(async {
        let server = echo_server(Duration::from_secs(60));
        let client = admitted_client(&server);
        let dialed = dial(
            &client,
            server.identity.public_key(),
            &[server.address],
            DIAL_TIMEOUT,
        )
        .await
        .unwrap();
        let mut one = dialed.open_stream().await.unwrap();
        let mut two = dialed.open_stream().await.unwrap();
        two.write_all(b"two").await.unwrap();
        one.write_all(b"one").await.unwrap();
        let mut back = [0u8; 3];
        two.read_exact(&mut back).await.unwrap();
        assert_eq!(&back, b"two");
        one.read_exact(&mut back).await.unwrap();
        assert_eq!(&back, b"one");
        // One handshake for both.
        assert_eq!(server.seen.len(), 1);
    });
}

#[test]
fn closing_the_server_ends_the_connections_it_has() {
    smol::block_on(async {
        let server = echo_server(Duration::from_secs(60));
        let client = admitted_client(&server);
        let dialed = dial(
            &client,
            server.identity.public_key(),
            &[server.address],
            DIAL_TIMEOUT,
        )
        .await
        .unwrap();
        let mut stream = dialed.open_stream().await.unwrap();
        stream.write_all(b"x").await.unwrap();
        let mut back = [0u8; 1];
        stream.read_exact(&mut back).await.unwrap();

        server
            .endpoint
            .close(thinkterm_quic::CLOSE_TURNED_OFF.into(), b"");
        // As a socket the server closed: no more to read, and nobody to
        // write to.
        let read = smol::future::or(async { Some(stream.read(&mut back).await) }, async {
            smol::Timer::after(DIAL_TIMEOUT).await;
            None
        })
        .await;
        assert_eq!(read.unwrap().unwrap(), 0);
        let written = stream.write_all(b"y").await.unwrap_err();
        assert_eq!(written.kind(), std::io::ErrorKind::BrokenPipe);
        assert!(dialed.is_closed());
        assert_eq!(
            thinkterm_quic::closed_by_peer_with(&dialed.close_reason().unwrap()),
            Some(thinkterm_quic::CLOSE_TURNED_OFF)
        );
    });
}

#[test]
fn a_stream_the_other_end_finished_reads_to_its_end() {
    smol::block_on(async {
        let server = echo_server(Duration::from_secs(60));
        let client = admitted_client(&server);
        let dialed = dial(
            &client,
            server.identity.public_key(),
            &[server.address],
            DIAL_TIMEOUT,
        )
        .await
        .unwrap();
        let mut stream = dialed.open_stream().await.unwrap();
        stream.write_all(b"last words").await.unwrap();
        // Finishing twice is no error.
        stream.close().await.unwrap();
        stream.close().await.unwrap();
        let mut back = Vec::new();
        stream.read_to_end(&mut back).await.unwrap();
        assert_eq!(back, b"last words");
    });
}

/// A NAT that forgets its mapping during an outage. The client's
/// destination stays fixed but the server sees a new source port.
#[test]
fn a_stream_survives_lost_packets_and_a_change_of_address() {
    use smol::net::UdpSocket;

    async fn relay<T>(front: &UdpSocket, back: &UdpSocket, server: SocketAddr) -> T {
        let mut client = None;
        let mut upstream = [0; 2048];
        let mut downstream = [0; 2048];
        loop {
            let new_client = smol::future::or(
                async {
                    let (len, from) = front.recv_from(&mut upstream).await.unwrap();
                    back.send_to(&upstream[..len], server).await.unwrap();
                    Some(from)
                },
                async {
                    let (len, from) = back.recv_from(&mut downstream).await.unwrap();
                    assert_eq!(from, server);
                    front
                        .send_to(&downstream[..len], client.unwrap())
                        .await
                        .unwrap();
                    None
                },
            )
            .await;
            if let Some(from) = new_client {
                client = Some(from);
            }
        }
    }

    smol::block_on(smol::future::or(
        async {
            let server = echo_server(Duration::from_secs(60));
            let client = admitted_client(&server);
            let bind = || UdpSocket::bind((Ipv4Addr::LOCALHOST, 0));
            let front = bind().await.unwrap();
            let before = bind().await.unwrap();
            let after = bind().await.unwrap();
            assert_ne!(before.local_addr().unwrap(), after.local_addr().unwrap());
            let mut stream = smol::future::or(
                async {
                    let dialed = dial(
                        &client,
                        server.identity.public_key(),
                        &[front.local_addr().unwrap()],
                        DIAL_TIMEOUT,
                    )
                    .await
                    .unwrap();
                    let mut stream = dialed.open_stream().await.unwrap();
                    stream.write_all(b"before").await.unwrap();
                    let mut echoed = [0; 6];
                    stream.read_exact(&mut echoed).await.unwrap();
                    assert_eq!(&echoed, b"before");
                    stream
                },
                relay(&front, &before, server.address),
            )
            .await;

            // Lose a write in flight, then restore the path via another mapping.
            stream.write_all(b"during").await.unwrap();
            let mut dropped = [0; 2048];
            front.recv_from(&mut dropped).await.unwrap();
            smol::future::or(
                async {
                    stream.write_all(b"after").await.unwrap();
                    let mut echoed = [0; 11];
                    stream.read_exact(&mut echoed).await.unwrap();
                    assert_eq!(&echoed, b"duringafter");
                },
                relay(&front, &after, server.address),
            )
            .await;
            assert_eq!(server.seen.len(), 1);
        },
        async {
            smol::Timer::after(DIAL_TIMEOUT * 2).await;
            panic!("the stream did not recover");
        },
    ));
}
