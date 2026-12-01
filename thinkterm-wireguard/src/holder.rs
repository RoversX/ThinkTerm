//! Holding the machine's tunnels: what `thinkterm-tailnet` does beside the
//! tailnet's node, from the time it starts following the settings
//! ([`follow`]). A tunnel starts when the settings turn it on, starts anew
//! when its configuration changes, and stops when it is turned off or
//! removed. The machine's other processes ask for connections through
//! them on a socket of its own, and what the tunnels do goes to the report
//! they read.

use crate::config::TunnelConfig;
use crate::engine::Tunnel;
use crate::report::{write_report, Report, TunnelReport, TunnelState};
use crate::settings;
use crate::DialRequest;
use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use thinkterm_tailnet::Family;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// How often the settings file is looked at for a change another process
/// made, and the report written while the tunnels' counters move.
const POLL: Duration = Duration::from_secs(3);

/// How long a tunnel that would not start waits before it is tried again;
/// holding the tunnels when that failed too, after a few quicker tries.
const RETRY: Duration = Duration::from_secs(30);

/// The first wait of a process kept from the tunnels by another one, which
/// doubles up to POLL: the other may be on its way out, as the
/// predecessor's is when a mux server takes over.
const HELD_FIRST: Duration = Duration::from_millis(250);

/// A request or an answer longer than this is not one.
const LINE_MAX: usize = 4096;

/// The longest a dial may take, whatever its asker allows: a dial holds a socket of the
/// tunnel's stack, and buffers, until it ends. Twice what a dial is given by default
/// (`crate::DIAL_TIMEOUT`), and longer than a server takes to answer.
const MAX_DIAL: Duration = Duration::from_secs(120);

/// The tunnels as the socket answers for them, each with the import of
/// its configuration: running, or why it is not.
type Tunnels = Arc<Mutex<HashMap<String, (u64, Shared)>>>;

enum Shared {
    Up(Arc<Tunnel>),
    /// It could not start, or its configuration no longer decrypts: a
    /// connection asked of it is told so, rather than wait for it.
    Failed(String),
}

static WAKE: OnceLock<Mutex<mpsc::Sender<()>>> = OnceLock::new();
static FOLLOWING: AtomicBool = AtomicBool::new(false);
static OFF: AtomicBool = AtomicBool::new(false);

/// Holds the machine's tunnels in this process for as long as the
/// settings turn any on. Calling it again does nothing.
pub fn follow() {
    let (wake, woken) = mpsc::channel();
    if WAKE.set(Mutex::new(wake)).is_err() {
        return;
    }
    FOLLOWING.store(true, Ordering::SeqCst);
    let spawned = std::thread::Builder::new()
        .name("wireguard-settings".into())
        .spawn(move || {
            struct Ends;
            impl Drop for Ends {
                fn drop(&mut self) {
                    FOLLOWING.store(false, Ordering::SeqCst);
                }
            }
            let _ends = Ends;
            follow_loop(woken)
        });
    if let Err(err) = spawned {
        FOLLOWING.store(false, Ordering::SeqCst);
        log::error!("wireguard: starting the settings thread: {err}");
    }
}

/// Whether the settings thread runs: from [`follow`] until it ends.
pub fn is_following() -> bool {
    FOLLOWING.load(Ordering::SeqCst)
}

/// Whether the settings thread last found every tunnel off, and let go of
/// them: with the tailnet off too, `thinkterm-tailnet` ends. False until it
/// first looked.
pub fn is_off() -> bool {
    OFF.load(Ordering::SeqCst)
}

/// This process changed the settings: the settings thread looks again at
/// once, if this process has one.
pub(crate) fn settings_changed() {
    if let Some(wake) = WAKE.get() {
        let _ = wake.lock().unwrap().send(());
    }
}

/// The tunnels while this process holds them.
struct Held {
    /// Taken when it goes, and shut down without waiting for a lookup in
    /// flight (see `Drop`).
    runtime: Option<tokio::runtime::Runtime>,
    /// Released when dropped: another process may then hold the tunnels.
    _hold: std::fs::File,
    tunnels: HashMap<String, Running>,
    shared: Tunnels,
    socket: (tokio::task::JoinHandle<()>, PathBuf),
}

struct Running {
    /// The switch acted on: a new one (`up`) asks the servers anew.
    revision: u64,
    /// The import its configuration is from: what connections ask for.
    config_revision: u64,
    /// None for a tunnel whose configuration no longer decrypts: it stays
    /// in the report, failed, rather than out of it.
    config: Option<TunnelConfig>,
    tunnel: Option<Arc<Tunnel>>,
    state: TunnelState,
    /// When a tunnel that would not start is tried again.
    retry_at: Option<Instant>,
}

/// A tunnel turned off, changed or removed stops at once: a connection
/// through it holds it too, and ends with it rather than keep it running
/// beside the one that replaces it, on the same key.
impl Drop for Running {
    fn drop(&mut self) {
        if let Some(tunnel) = &self.tunnel {
            tunnel.stop();
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.socket.0.abort();
        let _ = std::fs::remove_file(&self.socket.1);
        self.shared.lock().unwrap().clear();
        self.tunnels.clear();
        // A lookup of a server's name may be blocking on a resolver that
        // has gone quiet: the settings thread does not wait for it.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// What the settings thread does after acting on the settings.
enum Next {
    /// Nothing until the settings change, or a tunnel's retry is due.
    Settled,
    /// Another process holds the tunnels, or holding them failed: look
    /// again soon.
    Again(TunnelState),
}

fn follow_loop(woken: mpsc::Receiver<()>) {
    let path = match settings::path() {
        Ok(path) => path,
        Err(err) => {
            log::error!("wireguard: {err:#}");
            return;
        }
    };
    let mut held: Option<Held> = None;
    let mut seen = None;
    let mut look = true;
    let mut revision = 0;
    let mut told: Option<Report> = None;
    // When to look again at tunnels another process holds, and how long
    // the wait before that was.
    let mut again: Option<(Instant, Duration, TunnelState)> = None;
    loop {
        let stamp = thinkterm_tailnet::shared::stamp(&path);
        let now = Instant::now();
        let due = held.as_ref().is_some_and(|held| {
            held.tunnels
                .values()
                .any(|running| running.retry_at.is_some_and(|at| now >= at))
        }) || again.as_ref().is_some_and(|(at, _, _)| now >= *at);
        if look || stamp != seen || due {
            seen = stamp;
            let (acted, next) = reconcile(&mut held);
            revision = acted.unwrap_or(revision);
            again = match next {
                Next::Settled => None,
                Next::Again(state) => {
                    // A failure is said once, not at every try; one that
                    // persists -- its socket's place taken, say -- is
                    // tried every RETRY, and another process holding the
                    // tunnels, which may be on its way out, every POLL.
                    let failed = matches!(state, TunnelState::Failed { .. });
                    if let TunnelState::Failed { error } = &state {
                        if again.as_ref().is_none_or(|(_, _, before)| before != &state) {
                            log::warn!("wireguard: {error}");
                        }
                    }
                    let most = if failed { RETRY } else { POLL };
                    let wait = again
                        .as_ref()
                        .map_or(HELD_FIRST, |(_, wait, _)| (*wait * 2).min(most));
                    Some((Instant::now() + wait, wait, state))
                }
            };
        }
        if let Some(held) = &held {
            let report = report(held, revision);
            if told.as_ref() != Some(&report) {
                write_report(&report);
                told = Some(report);
            }
        } else if let Some((_, _, state)) = &again {
            // Publish the reason for retrying unless a live holder reports for itself.
            let theirs = crate::report::read_live_report()
                .is_some_and(|report| report.pid != std::process::id());
            if !theirs {
                let report = unheld_report(revision, state);
                if told.as_ref() != Some(&report) {
                    write_report(&report);
                    told = Some(report);
                }
            }
        } else if told.as_ref().is_some_and(|told| !told.tunnels.is_empty()) {
            // Let go of: said once, for the report not to keep the last
            // counters of tunnels that are off.
            let report = Report {
                pid: std::process::id(),
                revision,
                tunnels: vec![],
            };
            write_report(&report);
            told = Some(report);
        }
        let sleep = again.as_ref().map_or(POLL, |(at, _, _)| {
            at.saturating_duration_since(Instant::now()).min(POLL)
        });
        look = match woken.recv_timeout(sleep) {
            Ok(()) => {
                // Asked again while it was busy -- connections waiting for
                // a tunnel to come up ask every 200 ms -- is one look.
                while woken.try_recv().is_ok() {}
                true
            }
            Err(mpsc::RecvTimeoutError::Timeout) => false,
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
    }
}

/// Starts and stops this process's tunnels to match the settings: the
/// revision acted on (None when the settings could not be read), and
/// whether to look again soon.
fn reconcile(held: &mut Option<Held>) -> (Option<u64>, Next) {
    let settings = match settings::load() {
        Ok(settings) => settings,
        Err(err) => {
            if settings::load_summary().is_err() {
                // A file that cannot be read turns nothing on, as the mux
                // server takes it (`settings::wanted`): the process is not
                // kept for it, and ends with the tailnet off. It is read
                // again after a while all the same, as one that could not be
                // read once -- no file handles left, a home on the network
                // -- may be read the next time: the tunnels come back then,
                // rather than at the file's next change. Said once, by the
                // caller, however often it is tried.
                OFF.store(true, Ordering::SeqCst);
                if held.take().is_some() {
                    log::info!("wireguard: the settings cannot be read: every tunnel is off");
                }
                return (
                    None,
                    Next::Again(TunnelState::Failed {
                        error: format!("the settings cannot be read: {err:#}"),
                    }),
                );
            }
            return (
                None,
                Next::Again(TunnelState::Failed {
                    error: format!("{err:#}"),
                }),
            );
        }
    };
    let revision = Some(settings.revision);
    // Every tunnel that is on, one that no longer decrypts too: it keeps
    // the process up, and shows as failed, rather than have the process
    // end and the mux server start it again for it, over and over.
    let wanted: HashMap<_, _> = settings
        .tunnels
        .into_iter()
        .filter(|tunnel| tunnel.enabled)
        .map(|tunnel| {
            (
                tunnel.name,
                (tunnel.revision, tunnel.config_revision, tunnel.config),
            )
        })
        .collect();
    if wanted.is_empty() {
        // Off first: the process ends on it, not once the tunnels have
        // gone, which may wait on a lookup.
        OFF.store(true, Ordering::SeqCst);
        if held.take().is_some() {
            log::info!("wireguard: every tunnel is off");
        }
        return (revision, Next::Settled);
    }
    OFF.store(false, Ordering::SeqCst);
    if held.is_none() {
        match settings::try_hold() {
            Ok(Some(hold)) => match Held::new(hold) {
                Ok(new) => *held = Some(new),
                Err(err) => {
                    return (
                        revision,
                        Next::Again(TunnelState::Failed {
                            error: format!("{err:#}"),
                        }),
                    );
                }
            },
            // Its predecessor's, on its way out after a takeover, or
            // another program's: looked at again soon.
            Ok(None) => return (revision, Next::Again(TunnelState::HeldElsewhere)),
            Err(err) => {
                return (
                    revision,
                    Next::Again(TunnelState::Failed {
                        error: format!("{err:#}"),
                    }),
                );
            }
        }
    }
    let held = held.as_mut().expect("held above");
    held.tunnels.retain(|name, running| {
        wanted
            .get(name)
            .is_some_and(|(_, _, config)| config == &running.config)
    });
    for (name, (tunnel_revision, config_revision, config)) in wanted {
        if let Some(running) = held.tunnels.get_mut(&name) {
            // The same configuration, imported again.
            running.config_revision = config_revision;
            if running.revision != tunnel_revision {
                running.revision = tunnel_revision;
                if let Some(tunnel) = &running.tunnel {
                    tunnel.request_probe();
                } else if running.retry_at.is_some() {
                    running.retry_at = Some(Instant::now());
                }
            }
            if running.retry_at.is_none_or(|at| Instant::now() < at) {
                continue;
            }
        }
        let Some(runnable) = config.clone() else {
            held.tunnels.insert(
                name,
                Running {
                    revision: tunnel_revision,
                    config_revision,
                    config: None,
                    tunnel: None,
                    state: TunnelState::Failed {
                        error: "its configuration can no longer be read here: import it again"
                            .to_string(),
                    },
                    retry_at: None,
                },
            );
            continue;
        };
        let started = held
            .runtime
            .as_ref()
            .expect("a runtime until the tunnels go")
            .block_on(Tunnel::start(&name, runnable));
        let running = match started {
            Ok(tunnel) => {
                log::info!("wireguard: {name} is up");
                Running {
                    revision: tunnel_revision,
                    config_revision,
                    config,
                    tunnel: Some(Arc::new(tunnel)),
                    state: TunnelState::Running,
                    retry_at: None,
                }
            }
            Err(err) => {
                log::warn!("wireguard: starting {name}: {err:#}");
                Running {
                    revision: tunnel_revision,
                    config_revision,
                    config,
                    tunnel: None,
                    state: TunnelState::Failed {
                        error: format!("{err:#}"),
                    },
                    retry_at: Some(Instant::now() + RETRY),
                }
            }
        };
        held.tunnels.insert(name, running);
    }
    let mut shared = held.shared.lock().unwrap();
    shared.clear();
    for (name, running) in &held.tunnels {
        let answer = match (&running.tunnel, &running.state) {
            (Some(tunnel), _) => Shared::Up(Arc::clone(tunnel)),
            (None, TunnelState::Failed { error }) => Shared::Failed(error.clone()),
            (None, _) => continue,
        };
        shared.insert(name.clone(), (running.config_revision, answer));
    }
    (revision, Next::Settled)
}

/// What this process reports while it is waiting to acquire the tunnels.
fn unheld_report(revision: u64, state: &TunnelState) -> Report {
    let mut tunnels: Vec<TunnelReport> = settings::load_summary()
        .unwrap_or_default()
        .into_iter()
        .filter(|tunnel| tunnel.enabled)
        .map(|tunnel| TunnelReport {
            name: tunnel.name,
            revision: tunnel.revision,
            config_revision: tunnel.config_revision,
            state: state.clone(),
            peers: vec![],
        })
        .collect();
    tunnels.sort_by(|a, b| a.name.cmp(&b.name));
    Report {
        pid: std::process::id(),
        revision,
        tunnels,
    }
}

impl Held {
    fn new(hold: std::fs::File) -> Result<Held> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("wireguard")
            .enable_all()
            .build()
            .context("starting the tunnels' runtime")?;
        let shared: Tunnels = Arc::default();
        let (listener, path) = {
            let _entered = runtime.enter();
            bind().context("opening the WireGuard holder socket")?
        };
        let socket = (runtime.spawn(serve(Arc::clone(&shared), listener)), path);
        Ok(Held {
            runtime: Some(runtime),
            _hold: hold,
            tunnels: HashMap::new(),
            shared,
            socket,
        })
    }
}

fn report(held: &Held, revision: u64) -> Report {
    let mut tunnels: Vec<TunnelReport> = held
        .tunnels
        .iter()
        .map(|(name, running)| TunnelReport {
            name: name.clone(),
            revision: running.revision,
            config_revision: running.config_revision,
            state: running.state.clone(),
            peers: running
                .tunnel
                .as_ref()
                .map(|tunnel| tunnel.peers())
                .unwrap_or_default(),
        })
        .collect();
    tunnels.sort_by(|a, b| a.name.cmp(&b.name));
    Report {
        pid: std::process::id(),
        revision,
        tunnels,
    }
}

#[cfg(unix)]
type Listener = tokio::net::UnixListener;
#[cfg(windows)]
type Listener = async_io::Async<wezterm_uds::UnixListener>;

/// The socket the machine's other processes ask on. This process holds
/// the tunnels, so a socket already there is one a holder that has gone
/// left behind. On Windows it takes the folder's permissions, as the
/// tailnet's socket does.
fn bind() -> Result<(Listener, PathBuf)> {
    let path = settings::socket_path()?;
    if let Some(parent) = path.parent() {
        thinkterm_tailnet::shared::create_private_dir(parent)?;
    }
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err).with_context(|| format!("removing {}", path.display())),
    }
    #[cfg(unix)]
    let listener = {
        use std::os::unix::fs::PermissionsExt;
        let listener = std::os::unix::net::UnixListener::bind(&path)
            .with_context(|| format!("listening on {}", path.display()))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("making {} private", path.display()))?;
        listener.set_nonblocking(true)?;
        Listener::from_std(listener)?
    };
    #[cfg(windows)]
    let listener = Listener::new(
        wezterm_uds::UnixListener::bind(&path)
            .with_context(|| format!("listening on {}", path.display()))?,
    )?;
    Ok((listener, path))
}

#[cfg(unix)]
async fn serve(tunnels: Tunnels, listener: Listener) {
    let user = nix::unistd::Uid::current().as_raw();
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                // This user's processes only, as the socket's mode says too.
                if stream.peer_cred().is_ok_and(|peer| peer.uid() == user) {
                    thinkterm_tailnet::shared::widen(&stream);
                    tokio::spawn(answer(Arc::clone(&tunnels), stream));
                } else {
                    tokio::spawn(refuse(stream));
                }
            }
            Err(err) => {
                log::warn!("wireguard: taking a connection from another process: {err}");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

#[cfg(windows)]
async fn serve(tunnels: Tunnels, listener: Listener) {
    use tokio_util::compat::FuturesAsyncReadCompatExt;
    loop {
        match listener.read_with(|listener| listener.accept()).await {
            Ok((stream, _)) => {
                let theirs = thinkterm_tailnet::shared::is_this_users(&stream);
                thinkterm_tailnet::shared::widen(&stream);
                match async_io::Async::new(stream) {
                    Ok(stream) if theirs => {
                        tokio::spawn(answer(Arc::clone(&tunnels), stream.compat()));
                    }
                    Ok(stream) => {
                        tokio::spawn(refuse(stream.compat()));
                    }
                    Err(err) => {
                        log::warn!("wireguard: taking a connection from another process: {err}")
                    }
                }
            }
            Err(err) => {
                log::warn!("wireguard: taking a connection from another process: {err}");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

async fn answer(tunnels: Tunnels, mut stream: impl AsyncRead + AsyncWrite + Unpin) {
    let Ok(Ok(request)) =
        tokio::time::timeout(Duration::from_secs(5), read_request(&mut stream)).await
    else {
        return;
    };
    let tunnel = match tunnels
        .lock()
        .unwrap()
        .get(&request.tunnel.name)
        .filter(|(revision, _)| *revision == request.tunnel.config_revision)
        .map(|(_, state)| state)
    {
        Some(Shared::Up(tunnel)) => Ok(Some(Arc::clone(tunnel))),
        Some(Shared::Failed(error)) => Err(error.clone()),
        None => Ok(None),
    };
    let tunnel = match tunnel {
        Ok(tunnel) => tunnel,
        Err(error) => {
            let line = format!(
                "error: the WireGuard tunnel {} could not start: {}\n",
                request.tunnel.name,
                error.replace('\n', " ")
            );
            let _ = stream.write_all(line.as_bytes()).await;
            return;
        }
    };
    let Some(tunnel) = tunnel else {
        // Turned on just now, and not up yet: no answer, which the asker
        // takes for "ask again" within its wait (see `crate::dial`), and
        // the settings looked at at once rather than at the next poll.
        let name = request.tunnel.name.clone();
        let expected = request.tunnel.config_revision;
        let coming = tokio::task::spawn_blocking(move || {
            settings::load_summary().is_ok_and(|tunnels| {
                tunnels.iter().any(|tunnel| {
                    tunnel.name == name
                        && tunnel.config_revision == expected
                        && tunnel.enabled
                        && !tunnel.unreadable
                })
            })
        })
        .await
        .unwrap_or(false);
        if coming {
            settings_changed();
            return;
        }
        let line = format!(
            "error: the requested configuration of WireGuard tunnel {} is no longer available\n",
            request.tunnel.name
        );
        let _ = stream.write_all(line.as_bytes()).await;
        return;
    };
    // The asker's limit, but never longer than MAX_DIAL: a dial holds a socket of the
    // tunnel's stack, and buffers, until it ends.
    let timeout = Duration::from_millis(request.timeout_ms).min(MAX_DIAL);
    let started = Instant::now();
    let stopped = tunnel.stopped();
    let connected = async {
        let addrs = addresses_in(&tunnel, &request).await?;
        let mut last = None;
        for (index, addr) in addrs.iter().enumerate() {
            let left = timeout.saturating_sub(started.elapsed());
            if left.is_zero() {
                break;
            }
            // Each address its share of what is left, the last all of it:
            // one that does not answer leaves time for the others.
            let share = left / u32::try_from(addrs.len() - index).unwrap_or(u32::MAX);
            match tunnel.connect(*addr, share).await {
                Ok(stream) => return Ok(stream),
                Err(err) => last = Some(err.context(addr.to_string())),
            }
        }
        Err(last.unwrap_or_else(|| anyhow::anyhow!("no answer within {}s", timeout.as_secs())))
    };
    // Whoever asked may give up meanwhile -- another of a host's addresses
    // answered first, or the session closed: the dial goes with them, and
    // the stack's socket for it (dropped, it is reset), rather than run on
    // to its end for no one. Nor does anything come from them before the
    // answer (`crate::dial` waits for it): what does is no dial of ours, and
    // ends this one, rather than be kept for after.
    let connected = {
        let gone = async {
            let mut buf = [0u8; 1];
            let _ = stream.read(&mut buf).await;
        };
        tokio::select! {
            connected = connected => Some(connected),
            _ = stopped => Some(Err(anyhow::anyhow!("the tunnel was turned off"))),
            _ = gone => None,
        }
    };
    let Some(connected) = connected else {
        return;
    };
    match connected {
        Ok(remote) => {
            // The connection ends with the tunnel, which it does not keep.
            let stopped = tunnel.stopped();
            drop(tunnel);
            if stream.write_all(b"ok\n").await.is_ok() {
                tokio::select! {
                    _ = bridge(remote, stream) => {}
                    _ = stopped => {}
                }
            }
        }
        Err(err) => {
            let err = err.context(format!(
                "connecting to {}:{} through the WireGuard tunnel {}",
                request.host, request.port, request.tunnel.name
            ));
            let line = format!("error: {}\n", format!("{err:#}").replace('\n', " "));
            let _ = stream.write_all(line.as_bytes()).await;
        }
    }
}

/// The addresses of the host asked for that the tunnel carries, in the
/// family asked for: the host itself when it is an address, else what
/// the system resolves it to.
async fn addresses_in(tunnel: &Tunnel, request: &DialRequest) -> Result<Vec<SocketAddr>> {
    let host = request
        .host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(&request.host);
    let all: Vec<SocketAddr> = match host.parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, request.port)],
        Err(_) => {
            let named = (host.to_string(), request.port);
            tokio::task::spawn_blocking(move || named.to_socket_addrs().map(Vec::from_iter))
                .await
                .context("resolving the host")?
                .with_context(|| format!("resolving {host}"))?
        }
    };
    let allowed = |addr: &SocketAddr| match request.family {
        Family::Any => true,
        Family::V4 => addr.is_ipv4(),
        Family::V6 => addr.is_ipv6(),
    };
    let inside: Vec<SocketAddr> = all
        .iter()
        .copied()
        .filter(allowed)
        .filter(|addr| tunnel.config().peer_for(addr.ip()).is_some())
        .collect();
    if inside.is_empty() {
        let listed: Vec<String> = all.iter().map(|addr| addr.ip().to_string()).collect();
        bail!(
            "{host} is at {}, which no server of the tunnel carries (AllowedIPs)",
            if listed.is_empty() {
                "no address".to_string()
            } else {
                listed.join(", ")
            }
        );
    }
    Ok(inside)
}

/// Turns away a process that is not this user's, saying so.
async fn refuse(mut stream: impl AsyncRead + AsyncWrite + Unpin) {
    let _ = tokio::time::timeout(Duration::from_secs(5), read_request(&mut stream)).await;
    let _ = stream
        .write_all(
            b"error: turned away by this machine's WireGuard tunnels, which answer their \
              own user's programs only\n",
        )
        .await;
}

async fn read_request(stream: &mut (impl AsyncRead + Unpin)) -> Result<DialRequest> {
    let mut line = Vec::new();
    loop {
        match stream.read_u8().await? {
            b'\n' => break,
            _ if line.len() >= LINE_MAX => bail!("not a request"),
            byte => line.push(byte),
        }
    }
    Ok(serde_json::from_slice(&line)?)
}

/// Copies both ways until either side ends, then closes both: the
/// tunnel's streams cannot half-close.
async fn bridge(a: impl AsyncRead + AsyncWrite, b: impl AsyncRead + AsyncWrite) {
    let (mut a_read, mut a_write) = tokio::io::split(a);
    let (mut b_read, mut b_write) = tokio::io::split(b);
    tokio::select! {
        _ = tokio::io::copy(&mut a_read, &mut b_write) => {}
        _ = tokio::io::copy(&mut b_read, &mut a_write) => {}
    }
}
