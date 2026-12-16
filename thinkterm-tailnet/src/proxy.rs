//! The machine's ThinkTerm processes reach the tailnet through the one
//! holding the node, `thinkterm-tailnet`: the app, `thinkterm ssh` and the
//! mux server. A connection is asked for on
//! a socket beside the settings that only this user can open, with a line
//! naming the host; the answer is a line too, and after "ok" the socket
//! carries the connection itself. Asking needs nothing of the library: only
//! the holder, built with the `node` feature, answers.
//!
//! On Windows the socket is AF_UNIX too, as the mux server's is there
//! (Windows 10 1803 and later have it; ThinkTerm needs 1809). A connection
//! through it is then a socket the SSH libraries take as they take a TCP
//! one, where a named pipe would have to be copied through a socket of its
//! own; and it is a file in this user's own folder, where a pipe's name is
//! in one namespace for the whole machine, for another user to take first.

use crate::status::Family;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, SocketAddr};
#[cfg(all(feature = "node", unix))]
use std::os::unix::net::UnixListener;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};
#[cfg(all(feature = "node", windows))]
use wezterm_uds::UnixListener;
#[cfg(windows)]
use wezterm_uds::UnixStream;
#[cfg(feature = "node")]
use {
    crate::datagrams,
    crate::node::{self, Shared},
    std::path::PathBuf,
    std::sync::Arc,
    tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
};

/// A request or an answer longer than this is not one.
const LINE_MAX: usize = 4096;

/// How long reaching the holder's socket may take: at once while it takes
/// connections, never while a stuck holder lets its backlog fill.
const CONNECT_WAIT: Duration = Duration::from_secs(2);

/// How long past the time it was given the holder may take to answer: its
/// last look the name up can start just before that runs out.
const ANSWER_SLACK: Duration = Duration::from_secs(5);

/// How often an asker waiting for the answer looks whether its session was
/// closed meanwhile.
const LOOK: Duration = Duration::from_millis(100);

/// The local leg of each connection gets this much buffer each way: macOS
/// gives a socket pair 8 KiB, which holds a copy over SSH far below what
/// the tailnet carries.
const SOCKET_BUFFER: usize = 512 * 1024;

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Request {
    host: String,
    port: u16,
    /// Missing from the requests of a process older than the holder.
    #[serde(default)]
    family: Family,
    timeout_ms: u64,
}

/// Asked of the node beside connections: the ways QUIC goes through it,
/// each a line of JSON too. None is shaped as a `Request` is, so that a
/// holder older than these turns one away -- it closes the socket without
/// a word -- rather than take it for a connection to make.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Ask {
    /// Datagrams between a port of this machine's own in the tailnet and
    /// `ip:port`, which is to be the address, of its family, of the machine
    /// `host` names there: a QUIC client's, to a server it signed in to
    /// over SSH through the tailnet. Answered "datagrams" and the node's
    /// address they go from, then carried as `thinkterm_quic::relay`
    /// frames them; or "none" when the tailnet has no such machine at that
    /// address.
    DatagramsTo {
        host: String,
        ip: IpAddr,
        port: u16,
        timeout_ms: u64,
    },
    /// Datagrams to and from this machine's address `ip` in the tailnet,
    /// at the first port free from `min_port` to `max_port`: a QUIC
    /// server's, for clients that came in to this machine's sshd through
    /// the node -- so only at an address it takes SSH in at. Answered as
    /// `DatagramsTo` is.
    DatagramsAt {
        ip: IpAddr,
        min_port: u16,
        max_port: u16,
    },
    /// Where the SSH connection that reaches this machine's sshd from
    /// `from` -- the loopback address sshd names as its client's -- came in
    /// from the tailnet: "arrival", the node's address it came to and the
    /// peer's it came from; or "none" for one that did not come through
    /// the node.
    SshArrival { from: SocketAddr },
}

/// What a line asked of the node asks for.
#[cfg(feature = "node")]
enum Wanted {
    Connection(Request),
    Other(Ask),
}

/// Gives a local socket the room SOCKET_BUFFER says. Best effort: one
/// that keeps the system's default still works, only slower.
#[cfg(unix)]
pub fn widen(socket: &impl std::os::fd::AsFd) {
    let socket = socket2::SockRef::from(socket);
    let _ = socket.set_send_buffer_size(SOCKET_BUFFER);
    let _ = socket.set_recv_buffer_size(SOCKET_BUFFER);
}

#[cfg(windows)]
pub fn widen(socket: &impl std::os::windows::io::AsSocket) {
    let socket = socket2::SockRef::from(socket);
    let _ = socket.set_send_buffer_size(SOCKET_BUFFER);
    let _ = socket.set_recv_buffer_size(SOCKET_BUFFER);
}

/// What asking the holder of the node came to.
pub enum Asked<T = socket2::Socket> {
    /// Nobody listens at `path`: no process here holds a node.
    Nobody,
    /// The holder went without answering, as one does whose node is on its
    /// way out (see `answer`): the node started in its place may answer.
    Gone,
    /// A connection, why there is none, or None when `host` is none of its
    /// machines or the holder kept its answer past any wait it could have.
    Answered(Option<Result<T>>),
}

/// What reading the holder's answer came to.
enum Answer {
    Line(String),
    /// It went without one.
    Gone,
    /// It kept it past any wait it could have.
    Late,
}

/// A connection to `host:port` through the node of the process listening
/// at `path`, which has `timeout` to make it.
pub(crate) fn ask(
    path: &Path,
    host: &str,
    port: u16,
    family: Family,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Asked {
    let request = Request {
        host: host.to_string(),
        port,
        family,
        timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
    };
    ask_with(path, &request, timeout, cancelled)
}

/// A connection asked of the process listening at `path` with `request`,
/// a line of JSON, answered the way the node answers (see `ask`): what a
/// WireGuard tunnel held by the same process is asked with too, on a
/// socket of its own.
pub fn ask_with(
    path: &Path,
    request: &impl Serialize,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Asked {
    let (answer, stream) = match answer_to(
        path,
        request,
        timeout.saturating_add(ANSWER_SLACK),
        cancelled,
    ) {
        Ok(answered) => answered,
        Err(asked) => return asked,
    };
    Asked::Answered(match answer.as_str() {
        "none" => None,
        "ok" => {
            widen(&stream);
            Some(into_socket(stream).context("taking over the connection"))
        }
        answer => Some(Err(refusal(answer))),
    })
}

/// Datagrams through the node of the process listening at `path`, as `ask`
/// says (`Ask::DatagramsTo` or `Ask::DatagramsAt`), with `timeout` for the
/// node to find the machine: the stream that carries them and the node's
/// address they go from.
pub(crate) fn ask_datagrams(
    path: &Path,
    ask: &Ask,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Asked<(socket2::Socket, SocketAddr)> {
    let (answer, stream) = match answer_to(path, ask, timeout, cancelled) {
        Ok(answered) => answered,
        Err(asked) => return asked,
    };
    Asked::Answered(match answer.as_str() {
        "none" => None,
        answer => Some(match answer.strip_prefix("datagrams ") {
            Some(at) => match at.parse::<SocketAddr>() {
                Ok(at) => {
                    widen(&stream);
                    into_socket(stream)
                        .map(|socket| (socket, at))
                        .context("taking over the datagrams")
                }
                Err(_) => Err(anyhow!("the tailnet's node gave no answer it could read")),
            },
            None => Err(refusal(answer)),
        }),
    })
}

/// Where the SSH connection that reaches this machine's sshd from `from`
/// came in from the tailnet, as the node of the process listening at
/// `path` says (`Ask::SshArrival`): the node's address it came to and the
/// peer's it came from.
pub(crate) fn ask_ssh_arrival(
    path: &Path,
    from: SocketAddr,
    timeout: Duration,
) -> Asked<(SocketAddr, SocketAddr)> {
    let ask = Ask::SshArrival { from };
    let (answer, _stream) =
        match answer_to(path, &ask, timeout.saturating_add(ANSWER_SLACK), &|| false) {
            Ok(answered) => answered,
            Err(asked) => return asked,
        };
    Asked::Answered(match answer.as_str() {
        "none" => None,
        answer => Some(arrival_of(answer)),
    })
}

/// An "arrival" answer's two addresses.
fn arrival_of(answer: &str) -> Result<(SocketAddr, SocketAddr)> {
    let Some(addresses) = answer.strip_prefix("arrival ") else {
        return Err(refusal(answer));
    };
    match addresses.split(' ').collect::<Vec<_>>()[..] {
        [at, from] => Ok((at.parse()?, from.parse()?)),
        _ => bail!("the tailnet's node gave no answer it could read"),
    }
}

/// Why the holder said there is none, as it said it.
fn refusal(answer: &str) -> anyhow::Error {
    anyhow!("{}", answer.strip_prefix("error: ").unwrap_or(answer))
}

/// The holder's answer to `request`, and the stream it came on, unless it
/// gave none: then what that came to (see `Asked`).
fn answer_to<T>(
    path: &Path,
    request: &impl Serialize,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> std::result::Result<(String, UnixStream), Asked<T>> {
    // Datagrams share one dial budget with QUIC. Never restart it after
    // connecting, writing the request or receiving part of a reply.
    let deadline = Instant::now().checked_add(timeout);
    if timeout.is_zero() || cancelled() {
        return Err(Asked::Answered(None));
    }
    let Some(mut stream) = connect_within(path, timeout.min(CONNECT_WAIT)) else {
        return Err(Asked::Nobody);
    };
    let Ok(mut line) = serde_json::to_vec(request) else {
        return Err(Asked::Answered(None));
    };
    line.push(b'\n');
    let socket = socket2::SockRef::from(&stream);
    if let Some(deadline) = deadline {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || socket.set_write_timeout(Some(left)).is_err() {
            return Err(Asked::Answered(None));
        }
    }
    // Closed before it read the request: it went without answering.
    if stream.write_all(&line).is_err()
        || socket2::SockRef::from(&stream)
            .set_write_timeout(None)
            .is_err()
    {
        return Err(Asked::Gone);
    }
    match read_answer(&mut stream, deadline, cancelled) {
        Ok(Answer::Line(answer)) => Ok((answer, stream)),
        Ok(Answer::Gone) => Err(Asked::Gone),
        // The selected network cannot connect.
        Ok(Answer::Late) => Err(Asked::Answered(None)),
        Err(err) => Err(Asked::Answered(Some(Err(err)))),
    }
}

/// A stream to the socket at `path`, if something listens there and takes
/// it within `wait`.
#[cfg(unix)]
pub(crate) fn connect_within(path: &Path, wait: Duration) -> Option<UnixStream> {
    let address = socket2::SockAddr::unix(path).ok()?;
    let socket = socket2::Socket::new(socket2::Domain::UNIX, socket2::Type::STREAM, None).ok()?;
    socket.connect_timeout(&address, wait).ok()?;
    socket.set_nonblocking(false).ok()?;
    Some(UnixStream::from(std::os::fd::OwnedFd::from(socket)))
}

/// Windows refuses a connection that a listener has no room for at once,
/// rather than keeping it waiting for room, so there is no wait to bound.
#[cfg(windows)]
pub(crate) fn connect_within(path: &Path, wait: Duration) -> Option<UnixStream> {
    let _ = wait;
    UnixStream::connect_without_waiting(path).ok()
}

/// The connection the holder said "ok" to, as the SSH dialer takes it.
#[cfg(unix)]
fn into_socket(stream: UnixStream) -> std::io::Result<socket2::Socket> {
    stream.set_read_timeout(None)?;
    Ok(socket2::Socket::from(std::os::fd::OwnedFd::from(stream)))
}

/// On Windows the answer was waited for without a timeout on the socket
/// (see `read_byte`), so there is none to take off.
#[cfg(windows)]
fn into_socket(stream: UnixStream) -> std::io::Result<socket2::Socket> {
    use std::os::windows::io::{FromRawSocket, IntoRawSocket, OwnedSocket};
    // The stream gives its socket up, to be the one owner of it.
    let socket = unsafe { OwnedSocket::from_raw_socket(stream.into_raw_socket()) };
    Ok(socket2::Socket::from(socket))
}

/// The holder's answer, read a byte at a time: what follows it is the
/// connection's own.
fn read_answer(
    stream: &mut UnixStream,
    deadline: Option<Instant>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Answer> {
    let mut line = Vec::new();
    let mut previous_wait = None;
    loop {
        let wait = deadline.map_or(LOOK, |end| {
            end.saturating_duration_since(Instant::now()).min(LOOK)
        });
        if wait.is_zero() {
            log::warn!("tailnet: the process holding the node did not answer");
            return Ok(Answer::Late);
        }
        if previous_wait != Some(wait) && !look_while_reading(stream, wait) {
            return Ok(Answer::Gone);
        }
        previous_wait = Some(wait);
        let mut byte = [0u8; 1];
        match read_byte(stream, &mut byte, wait) {
            Ok(0) => return Ok(Answer::Gone),
            Ok(_) if byte[0] == b'\n' => {
                return Ok(Answer::Line(String::from_utf8_lossy(&line).into_owned()))
            }
            Ok(_) if line.len() < LINE_MAX => line.push(byte[0]),
            Ok(_) => bail!("the tailnet's node gave no answer it could read"),
            Err(err)
                if matches!(
                    err.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
                ) =>
            {
                if cancelled() {
                    bail!("the session was closed while connecting");
                }
            }
            Err(_) => return Ok(Answer::Gone),
        }
    }
}

/// Has each read of the answer give up after LOOK, for the asker to look
/// whether its session was closed. False when the connection has already
/// gone: macOS sets no timeout on a connection whose other end has closed.
#[cfg(unix)]
fn look_while_reading(stream: &UnixStream, wait: Duration) -> bool {
    stream.set_read_timeout(Some(wait)).is_ok()
}

/// On Windows the wait is the one in `read_byte`.
#[cfg(windows)]
fn look_while_reading(_stream: &UnixStream, _wait: Duration) -> bool {
    true
}

/// A byte of the answer, or TimedOut once LOOK has passed without one.
#[cfg(unix)]
fn read_byte(
    stream: &mut UnixStream,
    byte: &mut [u8; 1],
    _wait: Duration,
) -> std::io::Result<usize> {
    stream.read(byte)
}

/// Winsock has a receive that runs out of time leave its connection "in an
/// indeterminate state", and this one carries on after it; so the wait is
/// for something to read, and the read only comes after that.
#[cfg(windows)]
fn read_byte(
    stream: &mut UnixStream,
    byte: &mut [u8; 1],
    wait: Duration,
) -> std::io::Result<usize> {
    use std::os::windows::io::AsRawSocket;
    let mut wanted = [filedescriptor::pollfd {
        fd: stream.as_raw_socket() as _,
        events: filedescriptor::POLLIN,
        revents: 0,
    }];
    match filedescriptor::poll(&mut wanted, Some(wait)) {
        Ok(0) => Err(ErrorKind::TimedOut.into()),
        // Something to read, the end of the connection or an error: the
        // read says which.
        Ok(_) => stream.read(byte),
        Err(err) => Err(std::io::Error::other(err)),
    }
}

/// The socket for a node starting in this process. This process holds the
/// node (see settings::try_hold_node), so a socket already there is one a
/// holder that has gone left behind.
///
/// Windows has no mode to give the file: it takes the folder's
/// permissions, which under the user's profile let in this user, SYSTEM
/// and the Administrators group alone (see crate::settings), and `serve`
/// turns away any process that is not this user's.
#[cfg(feature = "node")]
pub(crate) fn bind() -> Result<(UnixListener, PathBuf)> {
    let path = crate::settings::socket_path()?;
    if let Some(parent) = path.parent() {
        crate::settings::create_private_dir(parent)?;
    }
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => return Err(err).with_context(|| format!("removing {}", path.display())),
    }
    let listener =
        UnixListener::bind(&path).with_context(|| format!("listening on {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("making {} private", path.display()))?;
        listener.set_nonblocking(true)?;
    }
    Ok((listener, path))
}

/// Answers the machine's other processes for as long as the node's runtime
/// runs.
#[cfg(all(feature = "node", unix))]
pub(crate) async fn serve(shared: Arc<Shared>, listener: UnixListener) {
    let listener = match tokio::net::UnixListener::from_std(listener) {
        Ok(listener) => listener,
        Err(err) => {
            log::warn!("tailnet: sharing the node with this machine's other processes: {err}");
            return;
        }
    };
    let user = nix::unistd::Uid::current().as_raw();
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                // This user's processes only, as the socket's mode says too.
                if stream.peer_cred().is_ok_and(|peer| peer.uid() == user) {
                    tokio::spawn(answer(Arc::clone(&shared), stream));
                } else {
                    tokio::spawn(refuse(stream));
                }
            }
            Err(err) => {
                log::warn!("tailnet: taking a connection from another process: {err}");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

/// Answers the machine's other processes for as long as the node's runtime
/// runs. Tokio has no AF_UNIX on Windows: the listener and the connections
/// it takes are async-io's, whose own thread watches them, and the node's
/// side of each is the Tokio one through tokio-util's compat. All of it
/// goes with the runtime, as on unix.
#[cfg(all(feature = "node", windows))]
pub(crate) async fn serve(shared: Arc<Shared>, listener: UnixListener) {
    use tokio_util::compat::FuturesAsyncReadCompatExt;
    let listener = match async_io::Async::new(listener) {
        Ok(listener) => listener,
        Err(err) => {
            log::warn!("tailnet: sharing the node with this machine's other processes: {err}");
            return;
        }
    };
    loop {
        match listener.read_with(|listener| listener.accept()).await {
            Ok((stream, _)) => {
                // This user's processes only, as the folder the socket is
                // in lets in too.
                let theirs = crate::windows::is_this_users(&stream);
                match async_io::Async::new(stream) {
                    Ok(stream) if theirs => {
                        tokio::spawn(answer(Arc::clone(&shared), stream.compat()));
                    }
                    Ok(stream) => {
                        tokio::spawn(refuse(stream.compat()));
                    }
                    Err(err) => {
                        log::warn!("tailnet: taking a connection from another process: {err}")
                    }
                }
            }
            Err(err) => {
                log::warn!("tailnet: taking a connection from another process: {err}");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

/// A connection from another process, as the node answers it.
#[cfg(feature = "node")]
trait Local: AsyncRead + AsyncWrite + Unpin + Send + 'static {
    /// `widen`, for the socket underneath.
    fn make_room(&self);
}

#[cfg(all(feature = "node", unix))]
impl Local for tokio::net::UnixStream {
    fn make_room(&self) {
        widen(self);
    }
}

#[cfg(all(feature = "node", windows))]
impl Local for tokio_util::compat::Compat<async_io::Async<wezterm_uds::UnixStream>> {
    fn make_room(&self) {
        widen(self.get_ref().get_ref());
    }
}

#[cfg(feature = "node")]
async fn answer(shared: Arc<Shared>, mut stream: impl Local) {
    let Ok(Ok(wanted)) =
        tokio::time::timeout(Duration::from_secs(5), read_request(&mut stream)).await
    else {
        return;
    };
    match wanted {
        Wanted::Connection(request) => connect(shared, stream, request).await,
        Wanted::Other(Ask::SshArrival { from }) => {
            // On its way out, it answers nothing: the node in its place
            // may know.
            if shared.is_going() {
                return;
            }
            let line = match shared.ssh_arrival(from) {
                Some(arrival) => format!("arrival {} {}\n", arrival.at, arrival.from),
                None => "none\n".to_string(),
            };
            let _ = stream.write_all(line.as_bytes()).await;
        }
        Wanted::Other(Ask::DatagramsTo {
            host,
            ip,
            port,
            timeout_ms,
        }) => {
            let to = SocketAddr::new(ip, port);
            let timeout = Duration::from_millis(timeout_ms);
            // The machine `host` names, at its address of the family `ip`
            // is of: `ip` itself, or nothing goes.
            let family = if ip.is_ipv4() { Family::V4 } else { Family::V6 };
            let resolved = {
                let shared = Arc::clone(&shared);
                tokio::task::spawn_blocking(move || {
                    shared.resolve(&host, family, node::starting_wait(timeout), &|| false)
                })
                .await
            };
            match resolved {
                Ok(Some(found)) if found == ip => {}
                Ok(_) if shared.is_going() => return,
                Ok(_) => {
                    let _ = stream.write_all(b"none\n").await;
                    return;
                }
                Err(_) => return,
            }
            let bound = match shared.own_address_like(ip) {
                Some(own) => shared.udp_bind(own, node::DYNAMIC_PORTS, Some(to)).await,
                None => Err(anyhow!(
                    "this machine has no IPv{} address in the tailnet",
                    if ip.is_ipv4() { 4 } else { 6 }
                )),
            };
            carry_datagrams(&shared, stream, bound, Some(to)).await;
        }
        Wanted::Other(Ask::DatagramsAt {
            ip,
            min_port,
            max_port,
        }) => {
            // For the clients that came in to sshd through the node: only
            // at an address it takes SSH in at.
            let bound = if shared.serves_ssh_at(ip) {
                shared.udp_bind(ip, min_port..=max_port, None).await
            } else {
                Err(anyhow!(
                    "this machine takes no SSH in at {ip} through the tailnet"
                ))
            };
            carry_datagrams(&shared, stream, bound, None).await;
        }
    }
}

/// Says where the datagrams of `bound` go from, then carries them (see
/// `datagrams::carry`), to and from `only` when it is given; or says why
/// there are none.
#[cfg(feature = "node")]
async fn carry_datagrams(
    shared: &Shared,
    mut stream: impl Local,
    bound: Result<datagrams::UdpSocket>,
    only: Option<SocketAddr>,
) {
    match bound {
        Ok(socket) => {
            let line = format!("datagrams {}\n", socket.local_addr());
            if stream.write_all(line.as_bytes()).await.is_ok() {
                stream.make_room();
                datagrams::carry(socket, stream, only).await;
            }
        }
        Err(_) if shared.is_going() => {}
        Err(err) => {
            let line = format!("error: {}\n", format!("{err:#}").replace('\n', " "));
            let _ = stream.write_all(line.as_bytes()).await;
        }
    }
}

/// Answers a connection asked for: through the node, then carried until
/// either end closes.
#[cfg(feature = "node")]
async fn connect(shared: Arc<Shared>, mut stream: impl Local, request: Request) {
    let timeout = Duration::from_millis(request.timeout_ms);
    let started = std::time::Instant::now();
    let resolved = {
        let shared = Arc::clone(&shared);
        let host = request.host.clone();
        let family = request.family;
        tokio::task::spawn_blocking(move || {
            shared.resolve(&host, family, node::starting_wait(timeout), &|| false)
        })
        .await
    };
    // A node on its way out answers nothing, rather than that it knows no
    // such machine or cannot reach it: the asker asks the node in its place.
    let ip = match resolved {
        Ok(Some(ip)) => ip,
        Ok(None) if shared.is_going() => return,
        Ok(None) => {
            let _ = stream.write_all(b"none\n").await;
            return;
        }
        Err(_) => return,
    };
    // What is left of the time, for the connection itself.
    let left = timeout.saturating_sub(started.elapsed());
    match shared
        .tcp_connect(SocketAddr::new(ip, request.port), left)
        .await
    {
        Ok(tailnet) => {
            if stream.write_all(b"ok\n").await.is_ok() {
                stream.make_room();
                node::bridge(tailnet, stream).await;
            }
        }
        Err(_) if shared.is_going() => {}
        Err(err) => {
            let err = err.context(format!(
                "connecting to {}:{} through the tailnet",
                request.host, request.port
            ));
            let line = format!("error: {}\n", format!("{err:#}").replace('\n', " "));
            let _ = stream.write_all(line.as_bytes()).await;
        }
    }
}

/// Turns away a process that is not this user's, saying so: it fails at
/// once with the reason, rather than take the silence for a holder on its
/// way out and ask again until it gives up. Its request is read first: a
/// connection closed with something in it unread may be reset, and the
/// answer lost with it.
#[cfg(feature = "node")]
async fn refuse(mut stream: impl Local) {
    let _ = tokio::time::timeout(Duration::from_secs(5), read_request(&mut stream)).await;
    let _ = stream
        .write_all(
            b"error: turned away by this machine's tailnet node, which answers \
              its own user's programs only (its log says why)\n",
        )
        .await;
}

#[cfg(feature = "node")]
async fn read_request(stream: &mut impl Local) -> Result<Wanted> {
    let mut line = Vec::new();
    loop {
        match stream.read_u8().await? {
            b'\n' => break,
            _ if line.len() >= LINE_MAX => bail!("not a request"),
            byte => line.push(byte),
        }
    }
    wanted(&line)
}

/// What a line asked of the node asks for: a connection, as every process
/// asked before there was anything else, or one of the others.
#[cfg(feature = "node")]
fn wanted(line: &[u8]) -> Result<Wanted> {
    if let Ok(request) = serde_json::from_slice(line) {
        return Ok(Wanted::Connection(request));
    }
    Ok(Wanted::Other(serde_json::from_slice(line)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    #[cfg(windows)]
    use wezterm_uds::UnixListener;

    /// A folder of its own for a socket. Socket paths are short; the
    /// default temp dir on macOS is not.
    #[cfg(unix)]
    fn socket_dir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("tt-")
            .tempdir_in("/tmp")
            .unwrap()
    }

    #[cfg(windows)]
    fn socket_dir() -> tempfile::TempDir {
        tempfile::Builder::new().prefix("tt-").tempdir().unwrap()
    }

    /// The connection `ask` handed over, as a stream again.
    #[cfg(unix)]
    fn stream_of(socket: socket2::Socket) -> UnixStream {
        UnixStream::from(std::os::fd::OwnedFd::from(socket))
    }

    #[cfg(windows)]
    fn stream_of(socket: socket2::Socket) -> UnixStream {
        use std::os::windows::io::{FromRawSocket, IntoRawSocket};
        // The socket's one owner hands it on.
        unsafe { UnixStream::from_raw_socket(socket.into_raw_socket()) }
    }

    /// A holder that answers the one request it gets with `answer`, then
    /// echoes whatever comes after. Returns the socket's path and the
    /// request it got.
    fn holder(
        answer: &'static str,
    ) -> (tempfile::TempDir, PathBuf, std::thread::JoinHandle<Request>) {
        let dir = socket_dir();
        let path = dir.path().join("tailnet.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let served = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = Vec::new();
            let mut byte = [0u8; 1];
            while stream.read(&mut byte).unwrap() == 1 && byte[0] != b'\n' {
                line.push(byte[0]);
            }
            stream.write_all(answer.as_bytes()).unwrap();
            let mut rest = [0u8; 4];
            if stream.read_exact(&mut rest).is_ok() {
                stream.write_all(&rest).unwrap();
            }
            serde_json::from_slice(&line).unwrap()
        });
        (dir, path, served)
    }

    /// What the holder at `path` answers for `host`, port 22.
    fn answer(path: &Path, host: &str, family: Family) -> Option<Result<socket2::Socket>> {
        match ask(path, host, 22, family, Duration::from_secs(5), &|| false) {
            Asked::Answered(answered) => answered,
            Asked::Nobody => panic!("nobody listened at {}", path.display()),
            Asked::Gone => panic!("the holder at {} went without answering", path.display()),
        }
    }

    #[test]
    fn a_connection_through_another_process_carries_on_after_its_ok() {
        let (_dir, path, served) = holder("ok\n");
        let socket = answer(&path, "server-a", Family::V6)
            .expect("the holder knew it")
            .unwrap();
        let mut stream = stream_of(socket);
        stream.write_all(b"ping").unwrap();
        let mut echoed = [0u8; 4];
        stream.read_exact(&mut echoed).unwrap();
        assert_eq!(&echoed, b"ping");
        assert_eq!(
            served.join().unwrap(),
            Request {
                host: "server-a".into(),
                port: 22,
                family: Family::V6,
                timeout_ms: 5000
            }
        );
    }

    #[test]
    fn a_request_without_a_family_allows_any() {
        let request: Request =
            serde_json::from_str(r#"{"host":"server-a","port":22,"timeout_ms":5000}"#).unwrap();
        assert_eq!(request.family, Family::Any);
    }

    #[test]
    fn an_unknown_host_gets_no_connection_from_the_holder() {
        let (_dir, path, served) = holder("none\n");
        assert!(answer(&path, "example.com", Family::Any).is_none());
        served.join().unwrap();
    }

    #[test]
    fn the_other_process_says_why_it_could_not_connect() {
        let (_dir, path, served) = holder("error: no answer within 5s\n");
        let err = answer(&path, "server-a", Family::Any)
            .expect("the holder knew it")
            .unwrap_err();
        assert_eq!(err.to_string(), "no answer within 5s");
        served.join().unwrap();
    }

    #[test]
    fn nobody_listening_is_told_from_a_holder_that_does_not_know_the_host() {
        let dir = socket_dir();
        let path = dir.path().join("tailnet.sock");
        assert!(matches!(
            ask(
                &path,
                "server-a",
                22,
                Family::Any,
                Duration::from_secs(5),
                &|| false
            ),
            Asked::Nobody
        ));
    }

    /// A holder that answers the one request it gets with `answer`, then
    /// echoes whatever comes after; and the line it was asked.
    fn holder_of_asks(
        answer: &'static str,
    ) -> (tempfile::TempDir, PathBuf, std::thread::JoinHandle<Vec<u8>>) {
        let dir = socket_dir();
        let path = dir.path().join("tailnet.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let served = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = Vec::new();
            let mut byte = [0u8; 1];
            while stream.read(&mut byte).unwrap() == 1 && byte[0] != b'\n' {
                line.push(byte[0]);
            }
            stream.write_all(answer.as_bytes()).unwrap();
            let mut rest = [0u8; 4];
            if stream.read_exact(&mut rest).is_ok() {
                stream.write_all(&rest).unwrap();
            }
            line
        });
        (dir, path, served)
    }

    fn datagrams_to() -> Ask {
        Ask::DatagramsTo {
            host: "server-a".into(),
            ip: "100.64.0.2".parse().unwrap(),
            port: 60000,
            timeout_ms: 4000,
        }
    }

    /// A holder from before there were datagrams reads every line as a
    /// connection to make: it is to find none in one of these.
    #[test]
    fn what_else_is_asked_is_never_taken_for_a_connection() {
        for ask in [
            datagrams_to(),
            Ask::DatagramsAt {
                ip: "100.64.0.2".parse().unwrap(),
                min_port: 60000,
                max_port: 61000,
            },
            Ask::SshArrival {
                from: "127.0.0.1:40000".parse().unwrap(),
            },
        ] {
            let line = serde_json::to_vec(&ask).unwrap();
            assert!(serde_json::from_slice::<Request>(&line).is_err());
            assert_eq!(serde_json::from_slice::<Ask>(&line).unwrap(), ask);
        }
    }

    #[cfg(feature = "node")]
    #[test]
    fn a_line_asks_for_a_connection_as_it_always_did_or_for_one_of_the_others() {
        let connection = br#"{"host":"server-a","port":22,"timeout_ms":5000}"#;
        assert!(matches!(wanted(connection), Ok(Wanted::Connection(_))));
        let ask = serde_json::to_vec(&datagrams_to()).unwrap();
        assert!(matches!(
            wanted(&ask),
            Ok(Wanted::Other(Ask::DatagramsTo { .. }))
        ));
        assert!(wanted(br#"{"datagrams_to":{}}"#).is_err());
        assert!(wanted(b"hello").is_err());
    }

    #[test]
    fn a_silent_datagram_holder_cannot_extend_the_dial_deadline() {
        let (_dir, path, served) = holder_of_asks("");
        let start = Instant::now();
        let timeout = Duration::from_millis(125);
        let reply = ask_datagrams(&path, &datagrams_to(), timeout, &|| false);
        let elapsed = start.elapsed();
        assert!(matches!(reply, Asked::Answered(None)));
        served.join().unwrap();
        assert!(elapsed < Duration::from_secs(1), "waited {elapsed:?}");
    }

    #[test]
    fn datagrams_come_with_the_address_they_go_from() {
        let (_dir, path, served) = holder_of_asks("datagrams 100.64.0.1:50123\n");
        let (socket, at) =
            match ask_datagrams(&path, &datagrams_to(), Duration::from_secs(5), &|| false) {
                Asked::Answered(Some(Ok(answered))) => answered,
                Asked::Answered(Some(Err(err))) => panic!("no datagrams: {err:#}"),
                _ => panic!("no answer"),
            };
        assert_eq!(at, "100.64.0.1:50123".parse::<SocketAddr>().unwrap());
        // The stream carries on after the answer.
        let mut stream = stream_of(socket);
        stream.write_all(b"ping").unwrap();
        let mut echoed = [0u8; 4];
        stream.read_exact(&mut echoed).unwrap();
        assert_eq!(&echoed, b"ping");
        let asked: Ask = serde_json::from_slice(&served.join().unwrap()).unwrap();
        assert_eq!(asked, datagrams_to());
    }

    #[test]
    fn datagrams_the_node_cannot_give_are_none_or_say_why() {
        let (_dir, path, served) = holder_of_asks("none\n");
        assert!(matches!(
            ask_datagrams(&path, &datagrams_to(), Duration::from_secs(5), &|| false),
            Asked::Answered(None)
        ));
        served.join().unwrap();
        let (_dir, path, served) =
            holder_of_asks("error: every UDP port asked for at 100.64.0.2 is taken\n");
        match ask_datagrams(&path, &datagrams_to(), Duration::from_secs(5), &|| false) {
            Asked::Answered(Some(Err(err))) => assert_eq!(
                err.to_string(),
                "every UDP port asked for at 100.64.0.2 is taken"
            ),
            _ => panic!("no reason given"),
        }
        served.join().unwrap();
        let (_dir, path, served) = holder_of_asks("datagrams somewhere\n");
        assert!(matches!(
            ask_datagrams(&path, &datagrams_to(), Duration::from_secs(5), &|| false),
            Asked::Answered(Some(Err(_)))
        ));
        served.join().unwrap();
    }

    #[test]
    fn an_ssh_arrival_is_where_it_came_to_and_from() {
        let from: SocketAddr = "127.0.0.1:40000".parse().unwrap();
        let (_dir, path, served) = holder_of_asks("arrival 100.64.0.2:22 100.64.0.1:51234\n");
        match ask_ssh_arrival(&path, from, Duration::from_secs(5)) {
            Asked::Answered(Some(Ok((at, came_from)))) => {
                assert_eq!(at, "100.64.0.2:22".parse().unwrap());
                assert_eq!(came_from, "100.64.0.1:51234".parse().unwrap());
            }
            _ => panic!("no arrival"),
        }
        let asked: Ask = serde_json::from_slice(&served.join().unwrap()).unwrap();
        assert_eq!(asked, Ask::SshArrival { from });

        let (_dir, path, served) = holder_of_asks("none\n");
        assert!(matches!(
            ask_ssh_arrival(&path, from, Duration::from_secs(5)),
            Asked::Answered(None)
        ));
        served.join().unwrap();
        assert!(arrival_of("arrival 100.64.0.2:22").is_err());
        assert!(arrival_of("arrival 100.64.0.2:22 here").is_err());
    }

    /// An answer slower than a look still arrives whole: on Windows the
    /// asker waits between reads rather than having them time out.
    #[test]
    fn a_slow_answer_is_read_whole() {
        let dir = socket_dir();
        let path = dir.path().join("tailnet.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let served = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut byte = [0u8; 1];
            while stream.read(&mut byte).unwrap() == 1 && byte[0] != b'\n' {}
            for part in [&b"err"[..], b"or: slo", b"w\n"] {
                std::thread::sleep(LOOK * 3);
                stream.write_all(part).unwrap();
            }
        });
        let err = answer(&path, "server-a", Family::Any)
            .expect("the holder knew it")
            .unwrap_err();
        assert_eq!(err.to_string(), "slow");
        served.join().unwrap();
    }
}
