//! The SSH sign-in a reconnect makes beside a QUIC redial that takes long
//! (`mux::ssh::ssh_sign_in_unattended`): it goes through where nothing need
//! be asked, and lets go of the connection at the first thing that would
//! be. An SSH server in this process answers. Nothing is executed on the
//! machine running the test.
use mux::connui::ConnectionUI;
use mux::ssh::{NobodyToAnswer, StoredPasswords};
use russh::keys::ssh_key::private::Ed25519Keypair;
use russh::keys::ssh_key::{LineEnding, PublicKey};
use russh::keys::PrivateKey;
use russh::server::{self, Auth};
use russh::MethodKind;
use std::collections::HashMap;
use std::io::Read;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Takes the one key, or the password "example", as its methods allow, and
/// counts what it is offered.
#[derive(Clone)]
struct Host {
    key: PublicKey,
    offered: Arc<AtomicUsize>,
    passwords: Arc<AtomicUsize>,
}

impl server::Handler for Host {
    type Error = anyhow::Error;

    async fn auth_publickey_offered(&mut self, _: &str, _: &PublicKey) -> anyhow::Result<Auth> {
        self.offered.fetch_add(1, Ordering::SeqCst);
        Ok(Auth::Accept)
    }

    async fn auth_publickey(&mut self, _: &str, key: &PublicKey) -> anyhow::Result<Auth> {
        self.offered.fetch_add(1, Ordering::SeqCst);
        Ok(if key.key_data() == self.key.key_data() {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn auth_password(&mut self, _: &str, password: &str) -> anyhow::Result<Auth> {
        self.offered.fetch_add(1, Ordering::SeqCst);
        self.passwords.fetch_add(1, Ordering::SeqCst);
        Ok(if password == "example" {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }
}

struct Fixture {
    domain: config::SshDomain,
    host: Host,
    /// One message each time the host's end of a connection is over.
    ended: smol::channel::Receiver<()>,
    _files: tempfile::TempDir,
}

/// A host taking `methods`. The desktop has the one key it takes, and the
/// host's own key on file if `known`.
async fn host(
    methods: &[MethodKind],
    known: bool,
    backend: config::SshBackend,
) -> anyhow::Result<Fixture> {
    let ip = Ipv4Addr::LOCALHOST;
    let files = tempfile::tempdir()?;
    let user_key = PrivateKey::from(Ed25519Keypair::from_seed(&[2; 32]));
    let key_file = files.path().join("id_ed25519");
    std::fs::write(&key_file, user_key.to_openssh(LineEnding::LF)?.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600))?;
    }
    let host_key = PrivateKey::from(Ed25519Keypair::from_seed(&[1; 32]));
    let listener = tokio::net::TcpListener::bind((ip, 0)).await?;
    let port = listener.local_addr()?.port();
    let known_hosts = files.path().join("known_hosts");
    std::fs::write(
        &known_hosts,
        if known {
            format!("[{ip}]:{port} {}\n", host_key.public_key().to_openssh()?)
        } else {
            String::new()
        },
    )?;
    let ssh = Arc::new(server::Config {
        keys: vec![host_key],
        methods: methods.into(),
        auth_rejection_time: Duration::ZERO,
        auth_rejection_time_initial: Some(Duration::ZERO),
        ..Default::default()
    });
    let host = Host {
        key: user_key.public_key().clone(),
        offered: Arc::default(),
        passwords: Arc::default(),
    };
    let (tell, ended) = smol::channel::unbounded();
    let serving = host.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let (ssh, host, tell) = (ssh.clone(), serving.clone(), tell.clone());
            tokio::spawn(async move {
                if let Ok(session) = server::run_stream(ssh, socket, host).await {
                    let _ = session.await;
                }
                let _ = tell.send(()).await;
            });
        }
    });
    let domain = config::SshDomain {
        name: format!("beside-{port}"),
        ssh_backend: Some(backend),
        remote_address: format!("{ip}:{port}"),
        username: Some("tester".into()),
        no_agent_auth: true,
        stored_password: Some("example".into()),
        ssh_option: HashMap::from([
            ("hostname".into(), ip.to_string()),
            ("identityfile".into(), key_file.display().to_string()),
            ("identitiesonly".into(), "yes".into()),
            (
                "userknownhostsfile".into(),
                known_hosts.display().to_string(),
            ),
            ("forwardagent".into(), "no".into()),
            ("proxycommand".into(), "none".into()),
        ]),
        ..Default::default()
    };
    Ok(Fixture {
        domain,
        host,
        ended,
        _files: files,
    })
}

/// Signs in unattended, well within the time a silent server is given.
async fn unattended(fixture: &Fixture) -> anyhow::Result<mux::ssh::SignedIn> {
    let config = mux::ssh::ssh_domain_to_ssh_config(&fixture.domain)?;
    let started = Instant::now();
    let signed_in = tokio::time::timeout(
        Duration::from_secs(10),
        mux::ssh::ssh_sign_in_unattended(config),
    )
    .await
    .expect("the unattended sign-in neither went through nor gave up");
    assert!(started.elapsed() < Duration::from_secs(10));
    signed_in
}

/// Signs in as a connection does, with the domain's stored password.
async fn attended(fixture: &Fixture) -> anyhow::Result<mux::ssh::SignedIn> {
    let domain = fixture.domain.clone();
    tokio::task::spawn_blocking(move || {
        mux::ssh::ssh_connect_with_ui_and_password_and_events(
            mux::ssh::ssh_domain_to_ssh_config(&domain)?,
            &mut ConnectionUI::new_headless(),
            StoredPasswords::of(&domain),
        )
    })
    .await?
}

/// Whether the host's end of a connection is over within a few seconds.
async fn let_go(fixture: &Fixture) -> bool {
    tokio::time::timeout(Duration::from_secs(5), fixture.ended.recv())
        .await
        .is_ok()
}

async fn exercise(backend: config::SshBackend) -> anyhow::Result<()> {
    // Keys alone, to a host on file: it goes through, having asked nothing,
    // and so does a sign-in made as a connection makes it.
    let keys = host(&[MethodKind::PublicKey], true, backend).await?;
    let signed_in = unattended(&keys).await?;
    assert!(!signed_in.asked);
    drop(signed_in);
    assert!(let_go(&keys).await, "the session was not let go");
    let signed_in = attended(&keys).await?;
    assert!(
        !signed_in.asked,
        "a sign-in with keys alone asked something"
    );
    assert_eq!(keys.host.passwords.load(Ordering::SeqCst), 0);
    drop(signed_in);

    // A host that takes a password alone: no password is sent, and the
    // connection is let go at once. Signing in as a connection does, the
    // stored password answers, and that counts as asked.
    let password = host(&[MethodKind::Password], true, backend).await?;
    let err = unattended(&password)
        .await
        .err()
        .expect("signed in to a host that takes a password alone");
    assert!(err.downcast_ref::<NobodyToAnswer>().is_some(), "{:#}", err);
    assert_eq!(password.host.passwords.load(Ordering::SeqCst), 0);
    assert!(let_go(&password).await, "the connection was kept");
    let signed_in = attended(&password).await?;
    assert!(
        signed_in.asked,
        "a sign-in with a stored password asked nothing"
    );
    assert_eq!(password.host.passwords.load(Ordering::SeqCst), 1);
    drop(signed_in);

    // A host whose key is not on file: nothing is offered to it, and the
    // connection is let go at once.
    let unknown = host(&[MethodKind::PublicKey], false, backend).await?;
    let err = unattended(&unknown)
        .await
        .err()
        .expect("signed in to a host whose key is not on file");
    assert!(err.downcast_ref::<NobodyToAnswer>().is_some(), "{:#}", err);
    assert_eq!(unknown.host.offered.load(Ordering::SeqCst), 0);
    assert!(let_go(&unknown).await, "the connection was kept");

    // A host that says nothing: the sign-in, dropped while it waits, as the
    // one beside a reconnect that got there first is, lets go of the
    // connection at once. Left to itself, libssh would wait 10 s.
    let silent = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let mut config = mux::ssh::ssh_domain_to_ssh_config(&keys.domain)?;
    config.insert("port".into(), silent.local_addr()?.port().to_string());
    let held = std::thread::spawn(move || -> std::io::Result<Instant> {
        let (mut socket, _) = silent.accept()?;
        socket.set_read_timeout(Some(Duration::from_secs(8)))?;
        let mut buf = [0u8; 256];
        // Read until the client lets go, or for 8 s.
        loop {
            match socket.read(&mut buf) {
                Ok(0) => return Ok(Instant::now()),
                Ok(_) => continue,
                Err(err) => {
                    return match err.kind() {
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => Err(err),
                        _ => Ok(Instant::now()),
                    }
                }
            }
        }
    });
    let waited = tokio::time::timeout(
        Duration::from_millis(500),
        mux::ssh::ssh_sign_in_unattended(config),
    )
    .await;
    assert!(waited.is_err(), "the sign-in ended by itself");
    let dropped = Instant::now();
    let closed = held
        .join()
        .unwrap()
        .map_err(|err| anyhow::anyhow!("the connection was kept 8 s: {}", err))?;
    assert!(
        closed.saturating_duration_since(dropped) < Duration::from_secs(3),
        "the connection was kept {:?} after the sign-in was dropped",
        closed.saturating_duration_since(dropped)
    );
    Ok(())
}

#[test]
fn a_sign_in_with_nobody_to_answer_goes_through_only_where_nothing_is_asked() {
    // Debug builds of the SSH tasks exceed libtest's stack.
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    for backend in [config::SshBackend::LibSsh, config::SshBackend::Ssh2] {
                        exercise(backend)
                            .await
                            .unwrap_or_else(|err| panic!("{:?}: {:#}", backend, err));
                    }
                })
        })
        .unwrap()
        .join()
        .unwrap();
}
