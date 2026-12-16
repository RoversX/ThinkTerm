//! Headless attaches along the path used by the TUI. An SSH server
//! answers quic-creds and the proxy, or stalls at a particular request.
//! Nothing is executed on the machine running the test.
use codec::{GetCodecVersionResponse, GetQuicCredsResponse, ListPanesResponse, Pdu, CODEC_VERSION};
use mux::connui::ConnectionUI;
use mux::domain::Domain;
use mux::Mux;
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::PrivateKey;
use russh::server::{self, Auth, Session};
use russh::{Channel, ChannelId, MethodKind};
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;
use thinkterm_quic::{Admitted, Identity, QuicStream};
use wezterm_client::domain::{ClientDomain, ClientDomainConfig};
use wezterm_client::plugin_link::PluginWay;

// Exercise the real sign-in, reconnect and fallback logs. From Info up
// they must not name the connection; Debug and Trace, read only to look
// into a problem, say what went wrong in full. Keep only the offending
// call site if a fixture value escapes.
struct CheckLogs;
static LEAKS: std::sync::Mutex<Vec<(&'static str, u32)>> = std::sync::Mutex::new(Vec::new());
static SAW_RTT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

impl log::Log for CheckLogs {
    fn enabled(&self, _: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        // russh is the fixture's SSH server, outside the client.
        if record.target().starts_with("russh") {
            return;
        }
        let line = record.args().to_string();
        if line.starts_with("QUIC #") && line.contains("RTT") {
            SAW_RTT.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if record.level() > log::Level::Info {
            return;
        }
        if [
            "127.0.0.1",
            "privacy-fixture-",
            "fixture cli",
            "--client-key",
            "private-stderr",
        ]
        .iter()
        .any(|value| line.contains(value))
        {
            let site = (
                record.file_static().unwrap_or("?"),
                record.line().unwrap_or(0),
            );
            let mut leaks = LEAKS.lock().unwrap();
            if !leaks.contains(&site) {
                leaks.push(site);
            }
        }
    }

    fn flush(&self) {}
}

#[derive(Clone)]
struct Host {
    user: String,
    creds: GetQuicCredsResponse,
    admitted: Arc<Admitted>,
    requests: Vec<u8>,
    proxy_only: bool,
    stall_credentials: bool,
    opens: Option<smol::channel::Sender<server::ChannelOpenHandle>>,
}

impl server::Handler for Host {
    type Error = anyhow::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> anyhow::Result<Auth> {
        assert_eq!((user, password), (self.user.as_str(), "example"));
        Ok(Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        _: Channel<server::Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut Session,
    ) -> anyhow::Result<()> {
        if let Some(opens) = &self.opens {
            opens.send(reply).await.unwrap();
        } else {
            reply.accept().await;
        }
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> anyhow::Result<()> {
        let cmd = std::str::from_utf8(data)?;
        session.channel_success(channel)?;
        session.extended_data(channel, 1, &b"private-stderr\n"[..])?;
        if let Some(key) = cmd.strip_prefix("fixture cli --prefer-mux quic-creds --client-key ") {
            assert!(!self.proxy_only, "the replacement sign-in tried QUIC again");
            if self.stall_credentials {
                // The exec succeeded, but its answer never reaches EOF.
                session.data(channel, vec![1, 2])?;
                return Ok(());
            }
            self.admitted.admit(&hex::decode(key)?)?;
            let mut bytes = Vec::new();
            Pdu::GetQuicCredsResponse(self.creds.clone()).encode(&mut bytes, 0)?;
            session.data(channel, bytes)?;
            session.exit_status_request(channel, 0)?;
            session.eof(channel)?;
            session.close(channel)?;
        } else {
            assert!(!self.stall_credentials, "reused the stalled SSH session");
            assert_eq!(cmd, "fixture cli --prefer-mux proxy");
        }
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> anyhow::Result<()> {
        self.requests.extend_from_slice(data);
        let mut input = self.requests.as_slice();
        while let Ok(request) = Pdu::decode(&mut input) {
            let mut reply = Vec::new();
            answer(request.pdu).encode(&mut reply, request.serial)?;
            session.data(channel, reply)?;
            let consumed = self.requests.len() - input.len();
            self.requests.drain(..consumed);
            input = self.requests.as_slice();
        }
        Ok(())
    }
}

fn answer(request: Pdu) -> Pdu {
    match request {
        Pdu::GetCodecVersion(_) => Pdu::GetCodecVersionResponse(GetCodecVersionResponse {
            codec_vers: CODEC_VERSION,
            version_string: config::wezterm_version().into(),
            server_id: "fixture".into(),
            executable_path: "/fixture".into(),
            config_file_path: None,
        }),
        Pdu::SetClientId(_) => Pdu::UnitResponse(codec::UnitResponse {}),
        Pdu::GetServerOsRelease(_) => {
            Pdu::GetServerOsReleaseResponse(codec::GetServerOsReleaseResponse {
                os_release_id: None,
            })
        }
        Pdu::ListPanes(_) => Pdu::ListPanesResponse(ListPanesResponse {
            tabs: vec![],
            tab_titles: vec![],
            window_titles: Default::default(),
            pane_labels: Default::default(),
            pane_machines: Default::default(),
            pane_pages: Default::default(),
        }),
        // Optional snapshots after attaching.
        _ => Pdu::ErrorResponse(codec::ErrorResponse {
            reason: "no snapshot".into(),
        }),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    StallCredentials,
    StallProxy,
    /// The proxy open stalls, then QUIC completes the attach.
    QuicWins,
    StallReverse,
    NoStreams,
    DropQuic,
    DropSsh,
    Refuse,
    WrongReply,
    /// The host gives a QUIC port where nothing answers.
    Silent,
}

async fn attach(
    mux: &Arc<Mux>,
    stop_at: &str,
    fault: Fault,
    backend: config::SshBackend,
) -> anyhow::Result<()> {
    let ip = Ipv4Addr::LOCALHOST;
    let identity = Identity::generate()?;
    let admitted = Arc::new(Admitted::new(Duration::from_secs(900)));
    let mut config = thinkterm_quic::server_config(&identity, admitted.clone())?;
    if fault == Fault::NoStreams {
        // A valid handshake need not grant any bidirectional streams.
        Arc::get_mut(&mut config.transport)
            .unwrap()
            .max_concurrent_bidi_streams(0u32.into());
    }
    let (endpoint, port) = thinkterm_quic::bind_server(ip.into(), 0..=0, config)?;
    // Bound, and never read.
    let silent = std::net::UdpSocket::bind((ip, 0))?;
    let port = if matches!(fault, Fault::Silent | Fault::StallProxy) {
        silent.local_addr()?.port()
    } else {
        port
    };
    // Each case has its own QUIC backoff key even if a port is reused.
    let user = format!("privacy-fixture-{stop_at}-{fault:?}-{backend:?}").to_lowercase();
    let (opens, opened) = smol::channel::bounded(1);
    let host = Host {
        user: user.clone(),
        creds: GetQuicCredsResponse {
            server_key: identity.public_key().to_vec(),
            address: ip.to_string(),
            port,
            idle_lifetime_secs: 900,
        },
        admitted,
        requests: Vec::new(),
        proxy_only: false,
        stall_credentials: fault == Fault::StallCredentials,
        opens: matches!(
            fault,
            Fault::StallReverse | Fault::StallProxy | Fault::QuicWins
        )
        .then_some(opens),
    };

    let listener = tokio::net::TcpListener::bind((ip, 0)).await?;
    let addr = listener.local_addr()?;
    let host_key = PrivateKey::from(Ed25519Keypair::from_seed(&[1; 32]));
    let known = tempfile::NamedTempFile::new()?;
    std::fs::write(
        known.path(),
        format!(
            "[{ip}]:{} {}\n",
            addr.port(),
            host_key.public_key().to_openssh()?
        ),
    )?;
    let ssh = Arc::new(server::Config {
        keys: vec![host_key],
        methods: (&[MethodKind::Password][..]).into(),
        auth_rejection_time: Duration::ZERO,
        auth_rejection_time_initial: Some(Duration::ZERO),
        ..Default::default()
    });
    // Only a broken SSH session allows a second sign-in. Otherwise a
    // successful fallback proves the original session was reused.
    let (disconnect, requested) = smol::channel::bounded(1);
    let (opening, proxy_started) = smol::channel::bounded(1);
    let mut ssh_server = tokio::spawn(async move {
        let mut host = host;
        if host.opens.is_some() {
            let (socket, _) = listener.accept().await.unwrap();
            let session = server::run_stream(ssh.clone(), socket, host.clone())
                .await
                .unwrap();
            // Accept quic-creds. Keep the next channel open request
            // unanswered while still reading from the TCP connection.
            opened.recv().await.unwrap().accept().await;
            let _pending = opened.recv().await.unwrap();
            if fault == Fault::QuicWins {
                opening.send(()).await.unwrap();
            }
            let _ = session.await;
            if fault != Fault::StallProxy {
                return;
            }
            // A successful attach now requires a fresh SSH connection.
            host.opens = None;
            host.proxy_only = true;
        }
        if matches!(fault, Fault::DropSsh | Fault::StallCredentials) {
            let (socket, _) = listener.accept().await.unwrap();
            let first = server::run_stream(ssh.clone(), socket, host.clone())
                .await
                .unwrap();
            if fault == Fault::DropSsh {
                requested.recv().await.unwrap();
                first
                    .handle()
                    .disconnect(
                        russh::Disconnect::ByApplication,
                        "fixture".into(),
                        "".into(),
                    )
                    .await
                    .unwrap();
            }
            // A stalled credentials channel must be shut down by the client
            // before the fixture will accept the replacement connection.
            let _ = first.await;
            host.stall_credentials = false;
            host.proxy_only = true;
        }
        let (socket, _) = listener.accept().await.unwrap();
        drop(listener);
        let _ = server::run_stream(ssh, socket, host).await.unwrap().await;
    });

    let domain = Arc::new(ClientDomain::new(ClientDomainConfig::Ssh(
        config::SshDomain {
            name: user.clone(),
            ssh_backend: Some(backend),
            remote_address: addr.to_string(),
            username: Some(user),
            remote_wezterm_path: Some("fixture".into()),
            no_agent_auth: true,
            stored_password: Some("example".into()),
            ssh_option: std::collections::HashMap::from([
                ("hostname".into(), ip.to_string()),
                ("wezterm_ssh_verbose".into(), "true".into()),
                (
                    "userknownhostsfile".into(),
                    known.path().display().to_string(),
                ),
                ("forwardagent".into(), "no".into()),
                ("proxycommand".into(), "none".into()),
            ]),
            ..Default::default()
        },
    )));
    mux.add_domain(&(domain.clone() as Arc<dyn Domain>));

    let quic = async {
        if matches!(
            fault,
            Fault::StallCredentials | Fault::Silent | Fault::StallProxy
        ) {
            return anyhow::Ok(());
        }
        if fault == Fault::QuicWins {
            // Do not answer QUIC until the worker is in the channel open.
            proxy_started.recv().await.unwrap();
        }
        let connection = endpoint.accept().await.unwrap().await?;
        if fault == Fault::NoStreams {
            connection.closed().await;
            return anyhow::Ok(());
        }
        let (send, recv) = connection.accept_bi().await?;
        let mut stream = QuicStream::new(connection.clone(), send, recv);
        loop {
            let request = match Pdu::decode_async(&mut stream, None).await {
                Ok(request) => request,
                Err(_) if matches!(fault, Fault::StallReverse | Fault::QuicWins) => {
                    connection.closed().await;
                    return anyhow::Ok(());
                }
                Err(err) => return Err(err),
            };
            if matches!(request.pdu, Pdu::SetClientId(_)) {
                // A lease push queued while registering belongs only to
                // this QUIC client. The replacement proxy sends no lease.
                Pdu::FrontendAccessState(codec::FrontendAccessState {
                    mode: codec::FrontendAccessMode::Handoff,
                    owner: None,
                    generation: 42,
                })
                .encode_async(&mut stream, 0)
                .await?;
            }
            if request.pdu.pdu_name() == stop_at {
                match fault {
                    Fault::NoStreams
                    | Fault::StallCredentials
                    | Fault::StallProxy
                    | Fault::QuicWins
                    | Fault::StallReverse
                    | Fault::Silent => unreachable!(),
                    Fault::DropQuic => connection.close(0u32.into(), b""),
                    Fault::DropSsh => {
                        // Ending the password-only sign-in ends QUIC too.
                        disconnect.send(()).await.unwrap();
                        connection.closed().await;
                    }
                    Fault::Refuse | Fault::WrongReply => {
                        let reply = if fault == Fault::WrongReply {
                            Pdu::UnitResponse(codec::UnitResponse {})
                        } else {
                            Pdu::ErrorResponse(codec::ErrorResponse {
                                reason: "mux refused".into(),
                            })
                        };
                        reply.encode_async(&mut stream, request.serial).await?;
                        connection.closed().await;
                    }
                }
                return anyhow::Ok(());
            }
            answer(request.pdu)
                .encode_async(&mut stream, request.serial)
                .await?;
        }
    };
    let attaching = async {
        let started = std::time::Instant::now();
        domain
            .attach_with_ui(None, ConnectionUI::new_headless())
            .await?;
        if fault == Fault::Silent {
            // SSH's proxy goes beside QUIC once QUIC's head start (1.2 s)
            // is over, rather than once QUIC gives up (4 s).
            let took = started.elapsed();
            assert!(took >= Duration::from_millis(1200), "{:?}", took);
            assert!(took < Duration::from_secs(4), "{:?}", took);
        }
        if matches!(fault, Fault::StallReverse | Fault::QuicWins) {
            let client = domain.connect_client().unwrap();
            let Some(PluginWay::Quic(dialed)) = client.plugin_way() else {
                panic!("expected a password-only QUIC connection");
            };
            let kept = client.verified_connect_session().unwrap();
            let wait = if fault == Fault::StallReverse {
                let err = kept.open_reverse_channel().await.err().unwrap();
                assert!(err.to_string().contains("timed out"));
                Duration::from_secs(2)
            } else {
                // The losing SSH open must still have a running watchdog.
                Duration::from_secs(23)
            };
            // The client must interrupt the blocked SSH backend itself,
            // even though the channel opener is still held here.
            tokio::time::timeout(wait, &mut ssh_server)
                .await
                .expect("the server still has an open SSH connection")?;
            dialed.closed().await;
            assert!(!kept.is_alive());
        }
        anyhow::Ok(())
    };
    let (served, attached) = tokio::join!(Box::pin(quic), Box::pin(attaching));
    served?;
    if matches!(fault, Fault::Refuse | Fault::WrongReply) {
        let error = attached.unwrap_err().to_string();
        if fault == Fault::Refuse {
            assert_eq!(error, "mux refused");
        } else {
            assert!(error.starts_with("unexpected response"), "{}", error);
        }
        assert!(domain.connect_client().is_none());
        ssh_server.abort();
        return Ok(());
    }
    attached?;
    if matches!(fault, Fault::StallReverse | Fault::QuicWins) {
        domain.perform_detach();
        return Ok(());
    }
    let client = domain
        .connect_client()
        .expect("attached on the first attempt");
    assert!(matches!(client.plugin_way(), Some(PluginWay::Ssh { .. })));
    assert!(client.verified_connect_session().unwrap().is_alive());
    assert!(domain.remote_access_state().is_none());
    domain.perform_detach();
    ssh_server.abort();
    Ok(())
}

#[test]
fn quic_reuses_a_healthy_ssh_session_and_retires_a_stalled_one() {
    log::set_logger(&CheckLogs).unwrap();
    log::set_max_level(log::LevelFilter::Trace);
    // Debug builds of the mux and SSH tasks together exceed libtest's stack.
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap()
                .block_on(exercise())
        })
        .unwrap()
        .join()
        .unwrap();
    assert!(SAW_RTT.load(std::sync::atomic::Ordering::Relaxed));
    let leaks = LEAKS.lock().unwrap();
    assert!(
        leaks.is_empty(),
        "connection details logged at {:?}",
        *leaks
    );
}

async fn exercise() {
    use config::SshBackend::{LibSsh, Ssh2};
    let _main = promise::spawn::SimpleExecutor::new();
    let executor = promise::spawn::ScopedExecutor::new();
    let mux = Arc::new(Mux::new(None));
    Mux::set_mux(&mux);
    for (stop_at, fault, backend) in [
        ("late-quic", Fault::QuicWins, Ssh2),
        ("proxy", Fault::StallProxy, Ssh2),
        ("open", Fault::NoStreams, LibSsh),
        ("GetCodecVersion", Fault::DropQuic, LibSsh),
        ("SetClientId", Fault::DropQuic, LibSsh),
        ("GetServerOsRelease", Fault::DropQuic, LibSsh),
        ("ListPanes", Fault::DropQuic, LibSsh),
        ("ListPanes", Fault::DropSsh, LibSsh),
        // Without a channel libssh2 depends on the OS reporting a FIN.
        #[cfg(any(
            target_os = "macos",
            target_os = "linux",
            target_os = "android",
            target_os = "freebsd",
            target_os = "illumos"
        ))]
        ("ListPanes", Fault::DropSsh, Ssh2),
        ("GetCodecVersion", Fault::Refuse, LibSsh),
        ("SetClientId", Fault::Refuse, LibSsh),
        ("ListPanes", Fault::Refuse, LibSsh),
        ("ListPanes", Fault::WrongReply, LibSsh),
        ("reverse", Fault::StallReverse, LibSsh),
        ("reverse", Fault::StallReverse, Ssh2),
        ("quic-creds", Fault::StallCredentials, LibSsh),
        ("open", Fault::Silent, LibSsh),
    ] {
        let budget = if matches!(
            fault,
            Fault::StallCredentials | Fault::StallProxy | Fault::QuicWins
        ) {
            30
        } else {
            10
        };
        tokio::time::timeout(
            Duration::from_secs(budget),
            executor.run(Box::pin(attach(&mux, stop_at, fault, backend))),
        )
        .await
        .unwrap_or_else(|_| panic!("attach timed out at {} {:?} {:?}", stop_at, fault, backend))
        .unwrap_or_else(|err| panic!("{} {:?} {:?}: {:#}", stop_at, fault, backend, err));
    }
    Mux::shutdown();
}
