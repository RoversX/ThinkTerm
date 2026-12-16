//! Keystrokes and replies over QUIC through the built-in tailnet's network
//! stack, as tcp_echo.rs has them over its TCP: two real stacks, a virtual
//! clock and an IP link, and QUIC set up as ThinkTerm sets it up
//! (thinkterm_quic's client and server configs) on each stack's UDP, the
//! way the holder carries a QUIC endpoint's datagrams through the node. No
//! control server, privileged network setup, or wall-clock thresholds.
//!
//! A keystroke or reply lost on the way costs what quinn's loss recovery
//! takes: its probe timeout -- a round trip, the peer's 25 ms ACK delay and
//! a millisecond -- and then the data's round trip, as the probe carries
//! the data ("probe data" in deps/quinn-proto/PATCHES.txt): two round trips
//! and 26 ms in all. Upstream quinn-proto 0.11.19's probe is a PING, and
//! the data goes out again only once that is answered: three round trips
//! and 26 ms. Through the tailnet's tuned TCP (tcp_echo.rs) it is a round
//! trip and its retransmission timeout.
//!
//! cargo test -p thinkterm-tailnet-engine --test quic_echo -- --nocapture
use std::io::{self, IoSliceMut};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use thinkterm_quic::{Admitted, Identity};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout, Instant};
use ts_netstack_smoltcp::netcore::{Channel, Config};
use ts_netstack_smoltcp::netsock::UdpSocket;
use ts_netstack_smoltcp::smoltcp::{
    phy::Medium,
    time,
    wire::{Ipv4Packet, Ipv6Packet, UdpPacket},
};
use ts_netstack_smoltcp::{CoreStack, CreateSocket, HasChannel, WakingPipe, WakingPipeDev};
use ts_netstack_smoltcp::{WakingPipeReceiver, WakingPipeSender};

/// A UDP payload longer than this carries stream data: QUIC's packets
/// with only an ACK or a PING in them are shorter (about 30 bytes), one
/// with a keystroke's 48 bytes longer (about 90).
const DATA_LONGER_THAN: usize = 64;

/// The stack's sizes, as the node's runtime sets them (ts_runtime).
fn config() -> Config {
    Config {
        mtu: 1280,
        udp_buffer_size: 256 * 1024,
        udp_message_count: 256,
        ..Default::default()
    }
}

fn endpoint(addr: SocketAddr) -> (Channel, WakingPipe, JoinHandle<()>) {
    let config = config();
    let (pipe, wire) = WakingPipe::unbounded();
    let mut dev = WakingPipeDev {
        pipe,
        mtu: config.mtu,
        medium: Medium::Ip,
    };
    let mut stack = CoreStack::new(config, time::Instant::ZERO);
    assert!(stack.direct_set_ips([addr.ip()]));
    let channel = stack.command_channel();
    let start = Instant::now();
    let task = tokio::spawn(async move {
        ts_netstack_smoltcp::run(
            &mut stack,
            &mut dev,
            || time::Instant::from_micros(start.elapsed().as_micros() as i64),
            sleep,
        )
        .await
    });
    (channel, wire, task)
}

#[derive(Default)]
struct Path {
    // Schedule losses on data, so a difference in ACK timing does not
    // change which keystrokes or replies are lost.
    lose: AtomicUsize,
    sent: AtomicUsize,
    extra_ms: AtomicU64,
}

impl Path {
    async fn carry(
        self: Arc<Self>,
        mut from: WakingPipeReceiver,
        to: WakingPipeSender,
        delay: Duration,
    ) {
        while let Some(bytes) = from.recv_async().await {
            let payload = match bytes[0] >> 4 {
                4 => Ipv4Packet::new_checked(bytes.as_ref()).unwrap().payload(),
                6 => Ipv6Packet::new_checked(bytes.as_ref()).unwrap().payload(),
                _ => unreachable!(),
            };
            let udp = UdpPacket::new_checked(payload).unwrap();
            if udp.payload().len() > DATA_LONGER_THAN {
                self.sent.fetch_add(1, Relaxed);
                if self
                    .lose
                    .fetch_update(Relaxed, Relaxed, |n| n.checked_sub(1))
                    .is_ok()
                {
                    continue;
                }
            }
            let delay = delay + Duration::from_millis(self.extra_ms.load(Relaxed));
            let to = to.clone();
            tokio::spawn(async move {
                sleep(delay).await;
                to.send(&bytes);
            });
        }
    }
}

/// A QUIC endpoint's socket on a stack's UDP: what quinn sends goes to
/// the stack, and what the stack takes in goes to quinn, as the holder's
/// stream carries them both ways (thinkterm-tailnet's proxy.rs).
#[derive(Debug)]
struct StackSocket {
    local: SocketAddr,
    out: mpsc::UnboundedSender<(SocketAddr, Vec<u8>)>,
    inbox: Mutex<mpsc::Receiver<(SocketAddr, Vec<u8>)>>,
}

impl StackSocket {
    fn start(socket: UdpSocket, local: SocketAddr) -> (Arc<Self>, [JoinHandle<()>; 2]) {
        let socket = Arc::new(socket);
        let (out, mut outgoing) = mpsc::unbounded_channel::<(SocketAddr, Vec<u8>)>();
        let (arrived, inbox) = mpsc::channel(256);
        let sending = Arc::clone(&socket);
        let send = tokio::spawn(async move {
            while let Some((to, datagram)) = outgoing.recv().await {
                if sending.send_to(to, &datagram).await.is_err() {
                    return;
                }
            }
        });
        let receive = tokio::spawn(async move {
            while let Ok((from, datagram)) = socket.recv_from_bytes().await {
                if arrived.send((from, datagram.to_vec())).await.is_err() {
                    return;
                }
            }
        });
        let socket = Arc::new(Self {
            local,
            out,
            inbox: Mutex::new(inbox),
        });
        (socket, [send, receive])
    }
}

/// Room to send, always: the queue to the stack takes everything.
#[derive(Debug)]
struct Room;

impl quinn::UdpPoller for Room {
    fn poll_writable(self: Pin<&mut Self>, _: &mut Context) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl quinn::AsyncUdpSocket for StackSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn quinn::UdpPoller>> {
        Box::pin(Room)
    }

    fn try_send(&self, transmit: &quinn::udp::Transmit) -> io::Result<()> {
        // One datagram a transmit: max_transmit_segments is 1.
        let _ = self
            .out
            .send((transmit.destination, transmit.contents.to_vec()));
        Ok(())
    }

    fn poll_recv(
        &self,
        cx: &mut Context,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [quinn::udp::RecvMeta],
    ) -> Poll<io::Result<usize>> {
        match self.inbox.lock().unwrap().poll_recv(cx) {
            Poll::Ready(Some((from, datagram))) => {
                let len = datagram.len().min(bufs[0].len());
                bufs[0][..len].copy_from_slice(&datagram[..len]);
                let mut got = quinn::udp::RecvMeta::default();
                got.addr = from;
                got.len = len;
                got.stride = len;
                got.ecn = None;
                got.dst_ip = Some(self.local.ip());
                meta[0] = got;
                Poll::Ready(Ok(1))
            }
            // The stack is gone: nothing more comes.
            Poll::Ready(None) | Poll::Pending => Poll::Pending,
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.local)
    }

    // As thinkterm_quic's relay says: no path MTU discovery, so QUIC
    // keeps to its 1200 bytes, inside the tailnet's 1280.
    fn may_fragment(&self) -> bool {
        true
    }
}

struct Link {
    client: (quinn::SendStream, quinn::RecvStream),
    server: (quinn::SendStream, quinn::RecvStream),
    input: Arc<Path>,
    reply: Arc<Path>,
    _endpoints: [quinn::Endpoint; 2],
    _connections: [quinn::Connection; 2],
    tasks: Vec<JoinHandle<()>>,
}

impl Drop for Link {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort()
        }
    }
}

impl Link {
    async fn open(rtt: u64, v6: bool) -> Self {
        let (local, remote): (SocketAddr, SocketAddr) = if v6 {
            (
                "[fd00::1]:50000".parse().unwrap(),
                "[fd00::2]:60000".parse().unwrap(),
            )
        } else {
            (
                "100.64.0.1:50000".parse().unwrap(),
                "100.64.0.2:60000".parse().unwrap(),
            )
        };
        let (a, left, run_a) = endpoint(local);
        let (b, right, run_b) = endpoint(remote);
        let input = Arc::new(Path::default());
        let reply = Arc::new(Path::default());
        let delay = Duration::from_millis(rtt / 2);
        let outgoing = tokio::spawn(input.clone().carry(left.rx, right.tx, delay));
        let incoming = tokio::spawn(reply.clone().carry(right.rx, left.tx, delay));
        let mut tasks = vec![run_a, run_b, outgoing, incoming];

        let (client_socket, pumps) = StackSocket::start(a.udp_bind(local).await.unwrap(), local);
        tasks.extend(pumps);
        let (server_socket, pumps) = StackSocket::start(b.udp_bind(remote).await.unwrap(), remote);
        tasks.extend(pumps);

        let client_identity = Identity::generate().unwrap();
        let server_identity = Identity::generate().unwrap();
        let admitted = Arc::new(Admitted::new(Duration::from_secs(60 * 60)));
        admitted.admit(client_identity.public_key()).unwrap();
        let runtime = Arc::new(quinn::TokioRuntime);
        let server = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            Some(thinkterm_quic::server_config(&server_identity, admitted).unwrap()),
            server_socket,
            runtime.clone(),
        )
        .unwrap();
        let client = quinn::Endpoint::new_with_abstract_socket(
            quinn::EndpointConfig::default(),
            None,
            client_socket,
            runtime,
        )
        .unwrap();
        let config =
            thinkterm_quic::client_config(&client_identity, server_identity.public_key()).unwrap();
        let (client_connection, server_connection) = timeout(Duration::from_secs(10), async {
            let connecting = client.connect_with(config, remote, "thinkterm").unwrap();
            let accepting = async { server.accept().await.unwrap().await };
            let (dialed, accepted) = tokio::join!(connecting, accepting);
            (dialed.unwrap(), accepted.unwrap())
        })
        .await
        .expect("QUIC handshake timed out");
        // A stream is announced with its first bytes.
        let (mut client_send, client_recv) = client_connection.open_bi().await.unwrap();
        client_send.write_all(b"hi").await.unwrap();
        let (server_send, mut server_recv) = server_connection.accept_bi().await.unwrap();
        let mut hi = [0; 2];
        server_recv.read_exact(&mut hi).await.unwrap();

        let mut link = Self {
            client: (client_send, client_recv),
            server: (server_send, server_recv),
            input,
            reply,
            _endpoints: [client, server],
            _connections: [client_connection, server_connection],
            tasks,
        };
        for n in 0..24 {
            assert_eq!(link.echo(n).await, rtt);
        }
        link.input.sent.store(0, Relaxed);
        link.reply.sent.store(0, Relaxed);
        link
    }

    async fn echo(&mut self, key: u8) -> u64 {
        let start = Instant::now();
        // Sizes stand in for an SSH record carrying one key and the reply,
        // as tcp_echo.rs has them: the mux protocol's frames are as small.
        let key_record = [key; 48];
        let reply_record = [key; 128];
        self.client.0.write_all(&key_record).await.unwrap();
        let mut got = [0; 48];
        timeout(Duration::from_secs(90), self.server.1.read_exact(&mut got))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got, key_record);
        self.server.0.write_all(&reply_record).await.unwrap();
        let mut got = [0; 128];
        timeout(Duration::from_secs(90), self.client.1.read_exact(&mut got))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got, reply_record);
        let elapsed = start.elapsed().as_millis() as u64;
        sleep(Duration::from_millis(150)).await;
        elapsed
    }
}

#[tokio::test(start_paused = true)]
async fn keystroke_latency() {
    const N: usize = 1000;
    for rtt in [20, 80, 200, 400] {
        for losses in [0, 1, 5] {
            let mut link = Link::open(rtt, false).await;
            let mut times = Vec::with_capacity(N);
            for n in 0..N {
                // Exactly this percentage of first transmissions on each
                // leg of the echo, as tcp_echo.rs loses them.
                if (n * losses) % 100 < losses {
                    link.input.lose.store(1, Relaxed);
                } else if (n * losses + 50) % 100 < losses {
                    link.reply.lose.store(1, Relaxed);
                }
                times.push(link.echo(n as u8).await);
            }
            times.sort_unstable();
            let p = |q: usize| times[N * q / 100 - 1];
            let input = link.input.sent.load(Relaxed) - N;
            let reply = link.reply.sent.load(Relaxed) - N;
            let extra = input + reply;
            println!(
                "quic rtt={rtt}ms loss={losses}% p50={} p95={} p99={} max={} extra={extra} (input {input}, reply {reply})",
                p(50),
                p(95),
                p(99),
                times[N - 1]
            );
            assert_eq!(p(50), rtt);
            if losses == 0 {
                assert_eq!(times[N - 1], rtt);
                assert_eq!(extra, 0);
            } else {
                // Two round trips and the probe timeout's 26 ms for one
                // loss, a little more where losses come close together.
                assert!(p(99) >= 2 * rtt + 26);
                assert!(
                    times[N - 1] <= 2 * rtt + 26 + rtt / 2 + 20,
                    "{}",
                    times[N - 1]
                );
                // Both of the timeout's probes carry what was lost. A reply
                // lost also carried the keystroke's acknowledgement, so the
                // keystroke's own probes may send it again as well.
                let lost = N * losses / 100;
                assert_eq!(reply, 2 * lost);
                assert!((2 * lost..=4 * lost).contains(&input), "{input}");
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_lost_keystroke_or_reply_costs_two_round_trips_and_the_probe_timeout() {
    let mut link = Link::open(80, true).await;
    link.input.lose.store(1, Relaxed);
    let input_loss = link.echo(1).await;
    link.echo(2).await;
    link.reply.lose.store(1, Relaxed);
    let echo_loss = link.echo(3).await;
    println!("quic rtt=80ms lost keystroke={input_loss}ms lost reply={echo_loss}ms");
    // The probe timeout (80 + 25 + 1), then the data's round trip: the
    // probe carries it.
    assert_eq!([input_loss, echo_loss], [80 + 106, 80 + 106]);
    // Each lost one goes out again in both of the timeout's probes. The
    // reply lost also carried the third keystroke's acknowledgement, so the
    // keystroke went out again in its own two probes too.
    assert_eq!(link.input.sent.load(Relaxed), 3 + 2 + 2);
    assert_eq!(link.reply.sent.load(Relaxed), 3 + 2);
    assert_eq!(link.echo(4).await, 80);
}

#[tokio::test(start_paused = true)]
async fn ordinary_delay_variation_sends_data_again_once() {
    let mut link = Link::open(80, true).await;
    for i in 0..100 {
        let extra = [0, 30, 5, 45, 10][i % 5];
        link.reply.extra_ms.store(extra, Relaxed);
        assert_eq!(link.echo(i as u8).await, 80 + extra);
    }
    // A delay longer than the probe timeout allows, before the estimate has
    // learned how much the delay varies, looks like a loss: the timeout's
    // two probes send what is in flight again. Once each way here, and
    // never again in the 100 echoes.
    assert_eq!(link.input.sent.load(Relaxed), 100 + 2);
    assert_eq!(link.reply.sent.load(Relaxed), 100 + 2);
}

#[tokio::test(start_paused = true)]
async fn a_burst_gets_through_whole_and_in_order() {
    let mut link = Link::open(80, false).await;
    // A screenful and more at once, as a picture or a fast scroll sends:
    // past the stack's old 4 KiB of UDP room, and one lost on the way.
    let bytes: Vec<u8> = (0..256_000_u32).map(|n| n as u8).collect();
    link.reply.lose.store(1, Relaxed);
    let transfer = async {
        link.server.0.write_all(&bytes).await.unwrap();
        let mut got = vec![0; bytes.len()];
        link.client.1.read_exact(&mut got).await.unwrap();
        assert_eq!(got, bytes);
    };
    timeout(Duration::from_secs(5), transfer).await.unwrap();
    assert_eq!(link.echo(1).await, 80);
}
