//! Loopback listeners live with the background node holder. A change of
//! route cancels its dials and connections while retaining the local port.

use crate::forward::{target, Forward, ForwardStatus, MAX_RULES};
use crate::{node, Status, Summary};
use std::collections::BTreeMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use tokio::sync::{watch, Semaphore};
use tokio::task::{JoinHandle, JoinSet};

#[derive(Clone)]
struct Route {
    shared: Arc<node::Shared>,
    to: SocketAddr,
    membership: String,
    peer: String,
}

impl PartialEq for Route {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
            && self.to == other.to
            && self.peer == other.peer
            && self.membership == other.membership
    }
}

struct Listener {
    route: watch::Sender<Option<Route>>,
    task: JoinHandle<()>,
}

#[derive(Default)]
pub(super) struct Listeners {
    ports: BTreeMap<u16, Listener>,
    // Never retry a failed activation, even if recording the failure on disk
    // temporarily fails. A user-initiated Start has a new activation number.
    failed: BTreeMap<u16, (u64, String)>,
    runtime: Option<tokio::runtime::Runtime>,
    quota: Option<Arc<Semaphore>>,
}

pub(super) fn session() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        std::env::var("THINKTERM_BACKGROUND_SESSION")
            .unwrap_or_else(|_| crate::forward::process_session().into())
    })
}

impl Listeners {
    fn close(&mut self, port: u16) {
        if let Some(listener) = self.ports.remove(&port) {
            drop(listener.route);
            // serve() joins all its clients before returning.
            let _ = self.runtime.as_ref().unwrap().block_on(listener.task);
        }
    }

    pub fn clear(&mut self) {
        for port in self.ports.keys().copied().collect::<Vec<_>>() {
            self.close(port);
        }
    }

    pub fn apply(
        &mut self,
        summary: Option<&Summary>,
        node: Option<&node::Node>,
    ) -> BTreeMap<u16, ForwardStatus> {
        let mut statuses = BTreeMap::new();
        let Some(settings) = summary.filter(|s| s.enabled) else {
            self.clear();
            return statuses;
        };
        let mut wanted = BTreeMap::new();
        for (&local, rule) in settings.forwards.rules.iter().take(MAX_RULES) {
            if local >= 1024
                && rule.port != 0
                && !rule.peer_id.is_empty()
                && rule.enabled(settings.forwards.restore, Some(session()))
                && crate::same_control_server(&rule.control_url, &settings.control_url)
            {
                wanted.insert(local, rule);
            }
        }
        self.failed.retain(|local, (activation, _)| {
            wanted
                .get(local)
                .is_some_and(|r| r.activation == *activation)
        });
        for port in self
            .ports
            .keys()
            .filter(|p| !wanted.contains_key(p))
            .copied()
            .collect::<Vec<_>>()
        {
            self.close(port);
        }
        for (local, rule) in wanted {
            let route = node.and_then(|node| Self::route(node, rule));
            let mut state = if route.is_some() {
                ForwardStatus::Listening
            } else {
                ForwardStatus::Waiting
            };
            if self.ports.get(&local).is_some_and(|l| l.task.is_finished()) {
                self.close(local);
            }
            if let Some(listener) = self.ports.get(&local) {
                listener.route.send_if_modified(|old| {
                    if *old == route {
                        false
                    } else {
                        *old = route;
                        true
                    }
                });
            } else if route.is_some() || self.failed.contains_key(&local) {
                if let Err(error) = self.bind_activation(local, rule, route) {
                    state = ForwardStatus::Failed(error.clone());
                    if let Err(err) = crate::update_if(|s| stop_failed_rule(s, local, rule, &error))
                    {
                        log::warn!("recording failed local forward on {local}: {err:#}");
                    }
                }
            }
            statuses.insert(local, state);
        }
        statuses
    }

    fn bind_activation(
        &mut self,
        local: u16,
        rule: &Forward,
        route: Option<Route>,
    ) -> Result<(), String> {
        if let Some((activation, error)) = self.failed.get(&local) {
            if *activation == rule.activation {
                return Err(error.clone());
            }
        }
        self.open(local, route).map_err(|err| {
            let error = err.to_string();
            self.failed.insert(local, (rule.activation, error.clone()));
            error
        })
    }

    fn route(node: &node::Node, rule: &Forward) -> Option<Route> {
        if !matches!(node.status(), Status::Connected { .. })
            || node.shared().is_going()
            || !crate::same_control_server(&node.config().control_url, &rule.control_url)
            || node.membership().as_deref() != Some(&rule.membership)
        {
            return None;
        }
        let ip = target(&node.peers(), &rule.peer_id)?.address()?;
        Some(Route {
            shared: node.shared(),
            to: SocketAddr::new(ip, rule.port),
            membership: rule.membership.clone(),
            peer: rule.peer_id.clone(),
        })
    }

    fn open(&mut self, local: u16, route: Option<Route>) -> std::io::Result<()> {
        let socket = bind_loopback(local)?;
        socket.listen(64)?;
        socket.set_nonblocking(true)?;
        if self.runtime.is_none() {
            self.runtime = Some(
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .thread_name("tailnet-forward")
                    .enable_all()
                    .build()?,
            );
        }
        let runtime = self.runtime.as_ref().unwrap();
        let _enter = runtime.enter();
        let listener = tokio::net::TcpListener::from_std(socket.into())?;
        let quota = self
            .quota
            .get_or_insert_with(|| Arc::new(Semaphore::new(64)))
            .clone();
        let (route, updates) = watch::channel(route);
        let task = runtime.spawn(serve(listener, updates, quota));
        self.ports.insert(local, Listener { route, task });
        Ok(())
    }
}

/// A new socket for one of our listeners: on Windows, one nobody else can
/// bind over.
fn listener_socket() -> std::io::Result<socket2::Socket> {
    let socket = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::STREAM, None)?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        use winapi::um::winsock2::{
            setsockopt, WSAGetLastError, SOCKET_ERROR, SOL_SOCKET, SO_EXCLUSIVEADDRUSE,
        };
        let yes = 1i32;
        if unsafe {
            setsockopt(
                socket.as_raw_socket() as _,
                SOL_SOCKET,
                SO_EXCLUSIVEADDRUSE,
                (&yes as *const i32).cast(),
                4,
            )
        } == SOCKET_ERROR
        {
            return Err(std::io::Error::from_raw_os_error(unsafe {
                WSAGetLastError()
            }));
        }
    }
    Ok(socket)
}

/// A socket bound to 127.0.0.1:`local`, refused while anything else listens
/// on that port, on the wildcard address too.
#[cfg(not(all(unix, not(any(target_os = "linux", target_os = "android")))))]
fn bind_loopback(local: u16) -> std::io::Result<socket2::Socket> {
    let socket = listener_socket()?;
    // An ordinary stop/start can leave accepted connections in TIME_WAIT.
    // Linux still refuses the bind while any socket listens on the port.
    #[cfg(unix)]
    socket.set_reuse_address(true)?;
    socket.bind(&SocketAddr::from((Ipv4Addr::LOCALHOST, local)).into())?;
    Ok(socket)
}

/// A socket bound to 127.0.0.1:`local`, refused while anything else listens
/// on that port, on the wildcard address too.
///
/// Under BSD rules (macOS) SO_REUSEADDR also lets 127.0.0.1 be bound over a
/// listener on the wildcard address, which would quietly take that
/// service's loopback traffic. So it is only used once nothing answers at
/// the port: what refused the plain bind was then connections in TIME_WAIT.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
fn bind_loopback(local: u16) -> std::io::Result<socket2::Socket> {
    let at = SocketAddr::from((Ipv4Addr::LOCALHOST, local));
    let socket = listener_socket()?;
    match socket.bind(&at.into()) {
        Ok(()) => return Ok(socket),
        Err(err) if err.kind() != std::io::ErrorKind::AddrInUse || answers(at) => return Err(err),
        Err(_) => {}
    }
    let socket = listener_socket()?;
    socket.set_reuse_address(true)?;
    socket.bind(&at.into())?;
    Ok(socket)
}

/// Whether something listens at `at`. Anything but a refusal counts, so a
/// listener too busy to answer is not bound over; a connection to itself
/// (a free port in the ephemeral range) does not.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
fn answers(at: SocketAddr) -> bool {
    match std::net::TcpStream::connect_timeout(&at, std::time::Duration::from_millis(500)) {
        Ok(stream) => stream.local_addr().ok() != Some(at),
        Err(err) => err.kind() != std::io::ErrorKind::ConnectionRefused,
    }
}

fn stop_failed_rule(
    settings: &mut crate::Settings,
    local: u16,
    requested: &Forward,
    error: &str,
) -> bool {
    let Some(rule) = settings.forwards.rules.get_mut(&local) else {
        return false;
    };
    if rule != requested {
        return false;
    }
    rule.session = None;
    rule.bind_error = Some(error.into());
    true
}

async fn serve(
    listener: tokio::net::TcpListener,
    mut route: watch::Receiver<Option<Route>>,
    quota: Arc<Semaphore>,
) {
    let mut clients = JoinSet::new();
    let mut failures = 0u32;
    loop {
        tokio::select! {
            biased;
            changed = route.changed() => {
                if changed.is_err() { break; }
                clients.shutdown().await;
            }
            _ = clients.join_next(), if !clients.is_empty() => {}
            accepted = listener.accept() => {
                let local = match accepted {
                    Ok((stream, _)) => {
                        failures = 0;
                        stream
                    }
                    Err(err) if matches!(err.kind(), std::io::ErrorKind::Interrupted | std::io::ErrorKind::ConnectionAborted) => continue,
                    // Out of descriptors or buffers for a moment: wait while
                    // the open connections finish. Only a listener that keeps
                    // failing, some seconds on end, ends to be bound anew.
                    Err(err) => {
                        failures += 1;
                        if failures > 50 {
                            break;
                        }
                        log::debug!("accepting a local forward: {err:#}");
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                        continue;
                    }
                };
                let Some(route) = route.borrow().clone() else { continue; };
                if clients.len() >= 16 { continue; }
                let Ok(permit) = Arc::clone(&quota).try_acquire_owned() else { continue; };
                clients.spawn(async move {
                    let _permit = permit;
                    if let Err(err) = route.shared.forward_local(&route.membership, &route.peer, route.to, local).await {
                        log::debug!("local forward to {}: {err:#}", route.to);
                    }
                });
            }
        }
    }
    // A simultaneous fork can retain the listener FD until exec completes.
    // On Unix stop accepting at the socket itself before acknowledging Stop.
    #[cfg(unix)]
    let _ = socket2::SockRef::from(&listener).shutdown(std::net::Shutdown::Both);
    drop(listener);
    clients.shutdown().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::{TcpListener, TcpStream};
    use std::time::Duration;

    #[test]
    fn a_bind_failure_stays_stopped_until_a_new_activation() {
        let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = occupied.local_addr().unwrap().port();
        let rule = Forward {
            host: "model".into(),
            port: 8000,
            peer_id: "n2".into(),
            membership: "test/n1".into(),
            control_url: None,
            session: Some("server".into()),
            activation: 1,
            bind_error: None,
        };
        let mut settings = crate::Settings::default();
        settings.forwards.rules.insert(port, rule.clone());
        let mut listeners = Listeners::default();
        let err = listeners.bind_activation(port, &rule, None).unwrap_err();
        drop(occupied);
        assert!(listeners.bind_activation(port, &rule, None).is_err());
        assert!(stop_failed_rule(&mut settings, port, &rule, &err));
        let saved = &settings.forwards.rules[&port];
        assert!(!saved.enabled(true, Some("server")));
        assert_eq!(saved.bind_error.as_ref(), Some(&err));
        let retry = Forward {
            activation: 2,
            ..rule.clone()
        };
        settings.forwards.rules.insert(port, retry.clone());
        assert!(!stop_failed_rule(&mut settings, port, &rule, &err));
        listeners.bind_activation(port, &retry, None).unwrap();
        listeners.clear();
    }

    #[test]
    fn a_busy_port_is_reported_and_a_paused_listener_releases_it_on_stop() {
        let occupied = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = occupied.local_addr().unwrap().port();
        let mut listeners = Listeners::default();
        assert_eq!(
            listeners.open(port, None).unwrap_err().kind(),
            std::io::ErrorKind::AddrInUse
        );
        drop(occupied);
        listeners.open(port, None).unwrap();
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut received = Vec::new();
        client.read_to_end(&mut received).unwrap();
        assert!(received.is_empty());
        drop(client);
        listeners.close(port);
        // Rebinding proves that close has released the original listening FD.
        // Probing a free ephemeral port with connect can self-connect on Linux.
        #[cfg(unix)]
        {
            listeners.open(port, None).unwrap();
            listeners.close(port);
        }
    }
}
