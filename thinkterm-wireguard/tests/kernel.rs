//! The engine against Linux's own WireGuard, the reference implementation:
//! each test runs in a user and network namespace of its own (`unshare -U
//! -r -n`), where it may make a kernel WireGuard device as root of that
//! namespace without being root of the machine, give it keys through
//! netlink (a few lines below rather than `wg`) and serve TCP on its
//! address; the engine connects to that through the tunnel. Nothing leaves
//! the namespace, and nothing of the machine's network is touched.
//!
//! Skipped, saying so, where the namespace cannot be had (unprivileged user
//! namespaces turned off) or the kernel has no WireGuard. The key renewal
//! and wall-clock latency tests run with `--ignored`.

#![cfg(target_os = "linux")]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener};
use std::process::Command;
use std::time::{Duration, Instant};
use thinkterm_wireguard::config::{parse, public_key_of, Key, TunnelConfig};
use thinkterm_wireguard::engine::Tunnel;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const SERVER_PORT: u16 = 51820;
const ECHO_PORT: u16 = 7000;

/// Runs `name` again in a namespace of its own, unless this is it already:
/// whether this process is the one to test in.
fn in_own_namespace(name: &str) -> bool {
    if std::env::var_os("THINKTERM_WG_NETNS").is_some() {
        return true;
    }
    let can = Command::new("unshare")
        .args(["-U", "-r", "-n", "true"])
        .status()
        .is_ok_and(|status| status.success());
    if !can {
        eprintln!("skipped: no user and network namespace of its own here");
        return false;
    }
    let status = Command::new("unshare")
        .args(["-U", "-r", "-n", "--"])
        .arg(std::env::current_exe().unwrap())
        .args([
            name,
            "--exact",
            "--nocapture",
            "--include-ignored",
            "--test-threads=1",
        ])
        .env("THINKTERM_WG_NETNS", "1")
        .status()
        .expect("running the test in its namespace");
    assert!(status.success(), "{name} failed in its namespace");
    false
}

fn ip(args: &str) {
    let status = Command::new("ip")
        .args(args.split_whitespace())
        .status()
        .unwrap();
    assert!(status.success(), "ip {args}");
}

/// The server: the kernel's WireGuard on wg0, 10.77.0.1 and fd77::1,
/// listening on 127.0.0.1:51820 for the one peer `client`. False when the
/// kernel has no WireGuard.
struct Server {
    key: Key,
}

impl Server {
    fn start(client: &Key, psk: Option<&Key>) -> Option<Server> {
        ip("link set lo up");
        let made = Command::new("ip")
            .args(["link", "add", "wg0", "type", "wireguard"])
            .status()
            .unwrap();
        if !made.success() {
            eprintln!("skipped: the kernel has no WireGuard");
            return None;
        }
        let server = Server {
            key: Key::generate(),
        };
        server.configure(client, psk);
        ip("addr add 10.77.0.1/24 dev wg0");
        ip("-6 addr add fd77::1/64 dev wg0 nodad");
        ip("link set wg0 up");
        Some(server)
    }

    fn configure(&self, client: &Key, psk: Option<&Key>) {
        wgnl::set_device(
            "wg0",
            &self.key.0,
            SERVER_PORT,
            &client.0,
            psk.map(|psk| &psk.0),
            &[
                ("10.77.0.2".parse().unwrap(), 32),
                ("fd77::2".parse().unwrap(), 128),
            ],
        )
        .expect("configuring wg0");
    }

    /// Gone and back on the same keys and port, as a server rebooted is.
    fn restart(&self, client: &Key, psk: Option<&Key>) {
        ip("link del wg0");
        ip("link add wg0 type wireguard");
        self.configure(client, psk);
        ip("addr add 10.77.0.1/24 dev wg0");
        ip("-6 addr add fd77::1/64 dev wg0 nodad");
        ip("link set wg0 up");
    }

    fn public_key(&self) -> Key {
        public_key_of(&self.key)
    }
}

/// Echoes every connection to `addr`, on threads of its own.
fn echo(addr: &str) {
    let listener = TcpListener::bind(addr).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            std::thread::spawn(move || {
                let mut buf = [0u8; 16 * 1024];
                loop {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            if stream.write_all(&buf[..n]).is_err() {
                                return;
                            }
                        }
                    }
                }
            });
        }
    });
}

fn client_config(private: &Key, server: &Key, psk: Option<&Key>, extra: &str) -> TunnelConfig {
    let psk = psk.map_or(String::new(), |psk| format!("PresharedKey = {psk}\n"));
    parse(&format!(
        "[Interface]\nPrivateKey = {private}\nAddress = 10.77.0.2/32, fd77::2/128\n\n\
         [Peer]\nPublicKey = {server}\n{psk}Endpoint = 127.0.0.1:{SERVER_PORT}\n\
         AllowedIPs = 10.77.0.1/32, fd77::1/128\n{extra}"
    ))
    .unwrap()
    .config
}

/// Sends `len` bytes through `tunnel` to the echo server at `remote` and
/// reads them back.
async fn round_trip(tunnel: &Tunnel, remote: &str, len: usize, timeout: Duration) {
    let remote: SocketAddr = remote.parse().unwrap();
    let stream = tunnel.connect(remote, timeout).await.expect("connecting");
    let (mut read, mut write) = tokio::io::split(stream);
    let sent: Vec<u8> = (0..len).map(|i| (i * 7 % 251) as u8).collect();
    let writing = {
        let sent = sent.clone();
        tokio::spawn(async move {
            write.write_all(&sent).await.unwrap();
            write
        })
    };
    let mut got = vec![0u8; len];
    tokio::time::timeout(Duration::from_secs(30), read.read_exact(&mut got))
        .await
        .expect("the echo came back in time")
        .unwrap();
    assert!(got == sent, "the echo came back changed");
    drop(writing.await.unwrap());
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap()
}

#[test]
fn a_tunnel_carries_tcp_to_the_kernels_wireguard() {
    if !in_own_namespace("a_tunnel_carries_tcp_to_the_kernels_wireguard") {
        return;
    }
    let private = Key::generate();
    let Some(server) = Server::start(&public_key_of(&private), None) else {
        return;
    };
    echo(&format!("10.77.0.1:{ECHO_PORT}"));
    echo(&format!("[fd77::1]:{ECHO_PORT}"));
    runtime().block_on(async {
        let tunnel = Tunnel::start(
            "test",
            client_config(&private, &server.public_key(), None, ""),
        )
        .await
        .unwrap();
        // Full-size packets both ways, the server's MTU (1420) above the
        // tunnel's (1280).
        round_trip(&tunnel, "10.77.0.1:7000", 1 << 20, Duration::from_secs(10)).await;
        round_trip(
            &tunnel,
            "[fd77::1]:7000",
            64 * 1024,
            Duration::from_secs(10),
        )
        .await;
        // Outside the tunnel's AllowedIPs, at once.
        let started = Instant::now();
        let err = tunnel
            .connect("10.77.0.9:7000".parse().unwrap(), Duration::from_secs(10))
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("outside the tunnel"), "{err:#}");
        assert!(started.elapsed() < Duration::from_secs(1));
        let peers = tunnel.peers();
        assert!(peers[0].last_handshake.is_some(), "{peers:?}");
        assert!(
            peers[0].rx_bytes > 1 << 20 && peers[0].tx_bytes > 1 << 20,
            "{peers:?}"
        );
        assert_eq!(peers[0].address.as_deref(), Some("127.0.0.1:51820"));
    });
    let seen = wgnl::peers("wg0").unwrap();
    assert!(seen[0].last_handshake > 0, "the kernel saw no handshake");
}

#[test]
fn a_preshared_key_has_to_match() {
    if !in_own_namespace("a_preshared_key_has_to_match") {
        return;
    }
    let private = Key::generate();
    let psk = Key::generate();
    let Some(server) = Server::start(&public_key_of(&private), Some(&psk)) else {
        return;
    };
    echo(&format!("10.77.0.1:{ECHO_PORT}"));
    runtime().block_on(async {
        let right = Tunnel::start(
            "test",
            client_config(&private, &server.public_key(), Some(&psk), ""),
        )
        .await
        .unwrap();
        round_trip(&right, "10.77.0.1:7000", 4096, Duration::from_secs(10)).await;
        drop(right);
        let wrong = Tunnel::start(
            "test",
            client_config(&private, &server.public_key(), Some(&Key::generate()), ""),
        )
        .await
        .unwrap();
        let refused = wrong
            .connect("10.77.0.1:7000".parse().unwrap(), Duration::from_secs(4))
            .await;
        assert!(refused.is_err(), "connected with the wrong pre-shared key");
    });
}

#[test]
fn a_server_that_restarts_is_reached_again() {
    if !in_own_namespace("a_server_that_restarts_is_reached_again") {
        return;
    }
    let private = Key::generate();
    let client = public_key_of(&private);
    let Some(server) = Server::start(&client, None) else {
        return;
    };
    echo(&format!("10.77.0.1:{ECHO_PORT}"));
    runtime().block_on(async {
        let tunnel = Tunnel::start(
            "test",
            client_config(&private, &server.public_key(), None, ""),
        )
        .await
        .unwrap();
        round_trip(&tunnel, "10.77.0.1:7000", 4096, Duration::from_secs(10)).await;
        // The server forgets the session; the tunnel still has it.
        // The echo's listener stays bound to the address, which is back.
        server.restart(&client, None);
        let started = Instant::now();
        round_trip(&tunnel, "10.77.0.1:7000", 4096, Duration::from_secs(45)).await;
        eprintln!("reached again after {:?}", started.elapsed());
    });
}

/// A host inside the tunnel that never answers -- what the server is sent
/// for it goes nowhere -- leaves the server sending nothing back but its
/// passive keepalive, after 10 s. The session stays, and the connections
/// on it with it: no new handshake for it.
#[test]
fn a_host_that_does_not_answer_leaves_the_session_as_it_is() {
    if !in_own_namespace("a_host_that_does_not_answer_leaves_the_session_as_it_is") {
        return;
    }
    let private = Key::generate();
    let Some(server) = Server::start(&public_key_of(&private), None) else {
        return;
    };
    ip("route add blackhole 10.77.1.0/24");
    echo(&format!("10.77.0.1:{ECHO_PORT}"));
    let config = parse(&format!(
        "[Interface]\nPrivateKey = {private}\nAddress = 10.77.0.2/32\n\n\
         [Peer]\nPublicKey = {}\nEndpoint = 127.0.0.1:{SERVER_PORT}\n\
         AllowedIPs = 10.77.0.1/32, 10.77.1.0/24\n",
        server.public_key()
    ))
    .unwrap()
    .config;
    runtime().block_on(async {
        let tunnel = Tunnel::start("test", config).await.unwrap();
        round_trip(&tunnel, "10.77.0.1:7000", 4096, Duration::from_secs(10)).await;
        let first = tunnel.peers()[0].last_handshake;
        assert!(first.is_some());
        // Longer than a server that sends nothing back is given.
        let err = tunnel
            .connect("10.77.1.5:22".parse().unwrap(), Duration::from_secs(25))
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("no answer"), "{err:#}");
        assert_eq!(
            tunnel.peers()[0].last_handshake,
            first,
            "a new handshake was made"
        );
        round_trip(&tunnel, "10.77.0.1:7000", 4096, Duration::from_secs(2)).await;
    });
}

/// A tunnel stopped while something still holds it: it says so to what
/// waits on it, and connects nowhere after.
#[test]
fn a_stopped_tunnel_says_so() {
    if !in_own_namespace("a_stopped_tunnel_says_so") {
        return;
    }
    let private = Key::generate();
    let Some(server) = Server::start(&public_key_of(&private), None) else {
        return;
    };
    echo(&format!("10.77.0.1:{ECHO_PORT}"));
    runtime().block_on(async {
        let tunnel = Tunnel::start(
            "test",
            client_config(&private, &server.public_key(), None, ""),
        )
        .await
        .unwrap();
        round_trip(&tunnel, "10.77.0.1:7000", 4096, Duration::from_secs(10)).await;
        let stopped = tunnel.stopped();
        tunnel.stop();
        tokio::time::timeout(Duration::from_secs(1), stopped)
            .await
            .expect("stopped at once");
        tokio::time::timeout(Duration::from_secs(1), tunnel.stopped())
            .await
            .expect("and so for whoever asks after");
        assert!(tunnel
            .connect("10.77.0.1:7000".parse().unwrap(), Duration::from_secs(2))
            .await
            .is_err());
    });
}

#[test]
fn a_persistent_keepalive_keeps_the_server_told() {
    if !in_own_namespace("a_persistent_keepalive_keeps_the_server_told") {
        return;
    }
    let private = Key::generate();
    let Some(server) = Server::start(&public_key_of(&private), None) else {
        return;
    };
    runtime().block_on(async {
        let _tunnel = Tunnel::start(
            "test",
            client_config(
                &private,
                &server.public_key(),
                None,
                "PersistentKeepalive = 1\n",
            ),
        )
        .await
        .unwrap();
        // With no connection at all, the server hears from the tunnel.
        tokio::time::sleep(Duration::from_secs(2)).await;
        let before = wgnl::peers("wg0").unwrap()[0].rx_bytes;
        tokio::time::sleep(Duration::from_secs(3)).await;
        let after = wgnl::peers("wg0").unwrap()[0].rx_bytes;
        assert!(before > 0, "no handshake without a connection");
        assert!(
            after >= before + 2 * 32,
            "{before} then {after}: no keepalives"
        );
    });
}

/// Cross-check the virtual TCP benchmark with an actual encrypted tunnel.
/// A UDP relay adds about 80 ms per round trip. After warmup, lose a single
/// outbound datagram every fourth exchange on an otherwise quiet stream.
#[test]
#[ignore = "wall-clock latency measurement with a Linux WireGuard peer"]
fn keystroke_after_one_lost_datagram() {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    use std::sync::Arc;
    use tokio::net::UdpSocket;
    use tokio::time::{sleep, timeout};

    if !in_own_namespace("keystroke_after_one_lost_datagram") {
        return;
    }
    let private = Key::generate();
    let Some(server) = Server::start(&public_key_of(&private), None) else {
        return;
    };
    echo(&format!("10.77.0.1:{ECHO_PORT}"));
    runtime().block_on(async {
        let mut config = client_config(&private, &server.public_key(), None, "");
        let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        config.peers[0].endpoint = relay.local_addr().unwrap().to_string();
        let dest: SocketAddr = ([127, 0, 0, 1], SERVER_PORT).into();
        let lose = Arc::new(AtomicBool::new(false));
        let drop_next = lose.clone();
        let path = tokio::spawn(async move {
            let mut buf = [0u8; 2048];
            let mut client = None;
            loop {
                let (len, from) = relay.recv_from(&mut buf).await.unwrap();
                let to = if from == dest {
                    client.unwrap()
                } else {
                    client = Some(from);
                    if drop_next.swap(false, Relaxed) {
                        continue;
                    }
                    dest
                };
                sleep(Duration::from_millis(40)).await;
                relay.send_to(&buf[..len], to).await.unwrap();
            }
        });
        let tunnel = Tunnel::start("test", config).await.unwrap();
        let stream = tunnel
            .connect(([10, 77, 0, 1], ECHO_PORT).into(), Duration::from_secs(10))
            .await
            .unwrap();
        let (mut read, mut write) = tokio::io::split(stream);
        let mut normal = Vec::new();
        let mut lost = Vec::new();
        for n in 0..35 {
            // Give the previous reply's ACK time to leave before arming loss.
            sleep(Duration::from_millis(170)).await;
            let outage = n >= 15 && n % 4 == 3;
            lose.store(outage, Relaxed);
            let start = Instant::now();
            let mut echo = [0; 48];
            write.write_all(&[n; 48]).await.unwrap();
            timeout(Duration::from_secs(5), read.read_exact(&mut echo))
                .await
                .unwrap()
                .unwrap();
            let elapsed = start.elapsed().as_millis();
            assert_eq!(echo, [n; 48]);
            assert!(!lose.load(Relaxed));
            if outage {
                lost.push(elapsed);
            } else {
                normal.push(elapsed);
            }
        }
        path.abort();
        normal.sort_unstable();
        lost.sort_unstable();
        let baseline = normal[normal.len() / 2];
        eprintln!("median echo {baseline} ms, echoes with one loss {lost:?} ms");
        assert!(lost[lost.len() / 2] < baseline + 750, "one-second stall");
    });
}

/// Two minutes and more: WireGuard renews a session's keys after 120 s.
#[test]
#[ignore]
fn a_long_connection_outlives_the_renewal_of_its_keys() {
    if !in_own_namespace("a_long_connection_outlives_the_renewal_of_its_keys") {
        return;
    }
    let private = Key::generate();
    let Some(server) = Server::start(&public_key_of(&private), None) else {
        return;
    };
    echo(&format!("10.77.0.1:{ECHO_PORT}"));
    runtime().block_on(async {
        let tunnel = Tunnel::start(
            "test",
            client_config(&private, &server.public_key(), None, ""),
        )
        .await
        .unwrap();
        let stream = tunnel
            .connect("10.77.0.1:7000".parse().unwrap(), Duration::from_secs(10))
            .await
            .unwrap();
        let (mut read, mut write) = tokio::io::split(stream);
        let first = wgnl::peers("wg0").unwrap()[0].last_handshake;
        let started = Instant::now();
        let mut n = 0u32;
        while started.elapsed() < Duration::from_secs(135) {
            write.write_all(&n.to_le_bytes()).await.unwrap();
            let mut back = [0u8; 4];
            tokio::time::timeout(Duration::from_secs(10), read.read_exact(&mut back))
                .await
                .expect("an answer within 10s")
                .unwrap();
            assert_eq!(u32::from_le_bytes(back), n);
            n += 1;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let last = wgnl::peers("wg0").unwrap()[0].last_handshake;
        assert!(last > first, "the keys were not renewed");
    });
}

#[path = "support/wgnl.rs"]
mod wgnl;
