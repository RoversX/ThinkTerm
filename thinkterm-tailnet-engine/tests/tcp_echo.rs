//! Keystrokes and replies through the TCP stack shared by the built-in
//! tailnet and WireGuard. Two real stacks, a virtual clock and an IP link.
//! No control server, privileged network setup, or wall-clock thresholds.
//!
//! cargo test -p thinkterm-tailnet-engine --test tcp_echo -- --nocapture
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout, Instant};
use ts_netstack_smoltcp::netcore::{Channel, Config};
use ts_netstack_smoltcp::netsock::TcpStream;
use ts_netstack_smoltcp::smoltcp::{
    phy::Medium,
    time,
    wire::{Ipv4Packet, Ipv6Packet, TcpPacket},
};
use ts_netstack_smoltcp::{
    CoreStack, CreateSocket, HasChannel, WakingPipe, WakingPipeDev, WakingPipeReceiver,
    WakingPipeSender,
};

fn endpoint(addr: SocketAddr, config: Config) -> (Channel, WakingPipe, JoinHandle<()>) {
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
            let tcp = TcpPacket::new_checked(payload).unwrap();
            if !tcp.payload().is_empty() {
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

struct Link {
    client: TcpStream,
    server: TcpStream,
    input: Arc<Path>,
    reply: Arc<Path>,
    tasks: [JoinHandle<()>; 4],
}

impl Drop for Link {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort()
        }
    }
}

impl Link {
    async fn open(rtt: u64, v6: bool, tuned: [bool; 2]) -> Self {
        let (local, remote): (SocketAddr, SocketAddr) = if v6 {
            (
                "[fd00::1]:50000".parse().unwrap(),
                "[fd00::2]:22".parse().unwrap(),
            )
        } else {
            (
                "100.64.0.1:50000".parse().unwrap(),
                "100.64.0.2:22".parse().unwrap(),
            )
        };
        let config = |tuned: bool| {
            let mut config = Config {
                mtu: 1280,
                tcp_buffer_size: 65536,
                ..Default::default()
            };
            if !tuned {
                config.tcp_interactive_recovery = false;
            }
            config
        };
        let (a, left, run_a) = endpoint(local, config(tuned[0]));
        let (b, right, run_b) = endpoint(remote, config(tuned[1]));
        let input = Arc::new(Path::default());
        let reply = Arc::new(Path::default());
        let delay = Duration::from_millis(rtt / 2);
        let outgoing = tokio::spawn(input.clone().carry(left.rx, right.tx, delay));
        let incoming = tokio::spawn(reply.clone().carry(right.rx, left.tx, delay));
        let (client, server) = timeout(Duration::from_secs(10), async {
            let listener = b.tcp_listen(remote).await.unwrap();
            tokio::try_join!(a.tcp_connect(local, remote), listener.accept()).unwrap()
        })
        .await
        .expect("TCP handshake timed out");
        let link = Self {
            client,
            server,
            input,
            reply,
            tasks: [run_a, run_b, outgoing, incoming],
        };
        for n in 0..24 {
            assert_eq!(link.echo(n).await, rtt);
        }
        link.input.sent.store(0, Relaxed);
        link.reply.sent.store(0, Relaxed);
        link
    }

    async fn echo(&self, key: u8) -> u64 {
        let start = Instant::now();
        // Sizes stand in for an SSH record carrying one key and the reply.
        for (from, to, record) in [
            (&self.client, &self.server, &[key; 48][..]),
            (&self.server, &self.client, &[key; 128][..]),
        ] {
            assert_eq!(from.send(record).await.unwrap(), record.len());
            let got = timeout(Duration::from_secs(90), to.recv_bytes())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(got.as_ref(), record);
        }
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
            for tuned in [false, true] {
                let link = Link::open(rtt, false, [tuned; 2]).await;
                let mut times = Vec::with_capacity(N);
                for n in 0..N {
                    // Exactly this percentage of first transmissions on each
                    // leg of the echo. Alternate the losses, never both at once.
                    if (n * losses) % 100 < losses {
                        link.input.lose.store(1, Relaxed);
                    } else if (n * losses + 50) % 100 < losses {
                        link.reply.lose.store(1, Relaxed);
                    }
                    times.push(link.echo(n as u8).await);
                }
                times.sort_unstable();
                let p = |q: usize| times[N * q / 100 - 1];
                let extra = link.input.sent.load(Relaxed) + link.reply.sent.load(Relaxed) - 2 * N;
                println!(
                    "tuned={tuned} rtt={rtt}ms loss={losses}% p50={} p95={} p99={} max={} extra={extra}",
                    p(50), p(95), p(99), times[N - 1]
                );
                assert_eq!(p(50), rtt);
                let dropped = 2 * N * losses / 100;
                // A lost echo may also carry the ACK of the key. Lost data
                // costs at most one additional copy in each direction.
                assert!((dropped..=dropped * 2).contains(&extra));
                if losses == 0 {
                    assert_eq!(times[N - 1], rtt);
                } else if tuned {
                    assert!(p(99) < rtt + 1000);
                    assert!(times[N - 1] <= rtt * 2 + 220);
                } else {
                    assert_eq!(p(99), rtt + 1000);
                }
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn upgrading_the_sending_side_is_enough_for_that_direction() {
    for (client, server) in [(false, true), (true, false)] {
        let link = Link::open(80, true, [client, server]).await;
        link.input.lose.store(1, Relaxed);
        let input_loss = link.echo(1).await;
        assert_eq!(input_loss, if client { 280 } else { 1080 });
        // Allow an unambiguous RTT sample after the retransmission.
        link.echo(2).await;
        link.reply.lose.store(1, Relaxed);
        let echo_loss = link.echo(3).await;
        assert_eq!(echo_loss, if server { 300 } else { 1080 });
    }
}

#[tokio::test(start_paused = true)]
async fn a_lost_probe_backs_off_and_waits_for_a_fresh_sample() {
    let link = Link::open(20, false, [true; 2]).await;
    // Original, probe and first RTO lost. Retransmit at 100, 320 and
    // 760 ms, with the ordinary 220 ms RTO doubling after it expires.
    link.input.lose.store(3, Relaxed);
    assert_eq!(link.echo(1).await, 780);
    assert_eq!(link.input.sent.load(Relaxed), 4);
    // The retransmitted data could not be timed. No new probe yet.
    link.input.lose.store(1, Relaxed);
    assert_eq!(link.echo(2).await, 900);
    assert_eq!(link.echo(3).await, 20);
    link.input.lose.store(1, Relaxed);
    assert_eq!(link.echo(4).await, 120);
}

#[tokio::test(start_paused = true)]
async fn ordinary_delay_variation_does_not_duplicate_data() {
    let link = Link::open(80, true, [true; 2]).await;
    for i in 0..100 {
        let extra = [0, 30, 5, 45, 10][i % 5];
        link.reply.extra_ms.store(extra, Relaxed);
        assert_eq!(link.echo(i as u8).await, 80 + extra);
    }
    assert_eq!(link.input.sent.load(Relaxed), 100);
    assert_eq!(link.reply.sent.load(Relaxed), 100);
}

#[tokio::test(start_paused = true)]
async fn a_gap_before_the_tail_delivers_every_byte_in_order() {
    let link = Link::open(80, false, [true; 2]).await;
    let bytes: Vec<u8> = (0..32_000_u32).map(|n| n as u8).collect();
    link.reply.lose.store(1, Relaxed);
    let transfer = async {
        assert_eq!(link.server.send(&bytes).await.unwrap(), bytes.len());
        let mut got = Vec::new();
        while got.len() < bytes.len() {
            let data = link.client.recv_bytes().await.unwrap();
            assert!(!data.is_empty());
            got.extend_from_slice(&data);
        }
        assert_eq!(got, bytes);
    };
    timeout(Duration::from_secs(2), transfer).await.unwrap();
    assert_eq!(link.echo(1).await, 80);
}
