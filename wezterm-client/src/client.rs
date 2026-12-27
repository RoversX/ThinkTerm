use crate::connection_io::{with_progress, write_pdu, Counted, IO_STALL_LIMIT};
use crate::domain::{ClientDomain, ClientDomainConfig};
use crate::host_shell::{self, Found, HostShell};
use crate::pane::ClientPane;
use anyhow::{anyhow, bail, Context};
use async_ossl::AsyncSslStream;
use async_trait::async_trait;
use codec::deferred::DeferredPdu;
use codec::*;
use config::{configuration, SshDomain, TlsDomainClient, UnixDomain, UnixTarget};
use filedescriptor::FileDescriptor;
use futures::FutureExt;
use mux::client::ClientId;
use mux::connui::ConnectionUI;
use mux::domain::{Domain, DomainId};
use mux::pane::PaneId;
use mux::ssh::{
    ssh_connect_with_ui_and_password, ssh_connect_with_ui_and_password_and_events, StoredPasswords,
};
use mux::Mux;
use openssl::ssl::{SslConnector, SslFiletype, SslMethod};
use openssl::x509::X509;
use portable_pty::Child;
use smol::channel::{bounded, unbounded, Receiver, Sender};
use smol::prelude::*;
use smol::{block_on, Async};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{Read, Write};
use std::marker::Unpin;
use std::net::TcpStream;
#[cfg(unix)]
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, RawFd};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use std::os::windows::io::{AsRawSocket, AsSocket, BorrowedSocket, RawSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;
use thinkterm_session::connection::{
    describe_handshake_failure, describe_server_build_mismatch, leads_back_to_this_process,
    ChannelSendError,
};
use thiserror::Error;
use wezterm_uds::UnixStream;

pub use thinkterm_session::connection::ConnectionPhase as ClientConnectionPhase;
pub use thinkterm_session::connection::VersionHandshakeStalled;

static NEXT_CONNECTION_GENERATION: AtomicU64 = AtomicU64::new(1);

#[derive(Error, Debug)]
#[error("Timeout")]
struct Timeout;

/// The bootstrap request got no answer. A server refusal, an incompatible
/// codec and a connection to our own mux must still reach the caller.
#[derive(Error, Debug)]
#[error(transparent)]
struct BootstrapTransportError(anyhow::Error);

enum ReaderMessage {
    SendPdu {
        pdu: Pdu,
        promise: Sender<anyhow::Result<Pdu>>,
        registration_required: bool,
    },
    /// `SetClientId` was acknowledged for this connection generation.  Only
    /// now may ordinary RPCs queued during reconnect reach the new session.
    RegistrationComplete {
        connection_generation: u64,
    },
    Readable,
    /// The connection has been idle for a while: send a keepalive ping,
    /// or declare the transport dead if the previous ping went unanswered.
    KeepaliveTick,
}

/// Only on final exit. A reconnect still needs the queued requests.
/// The last failed reply can wake a caller that queues its next request
/// (e.g. ListPanes after the optional OS query) as the reader exits.
/// Closing alone keeps the queued promise alive as long as that caller
/// holds a Client, leaving it waiting for the entire attach timeout.
fn close_reader_queue(receiver: &Receiver<ReaderMessage>) {
    receiver.close();
    while let Ok(message) = receiver.try_recv() {
        if let ReaderMessage::SendPdu { promise, .. } = message {
            let _ = promise.try_send(Err(ChannelSendError.into()));
        }
    }
}

const REGISTRATION_TIMEOUT: Duration = Duration::from_secs(150);
const REGISTRATION_BYTES: usize = 32 * 1024 * 1024;
const REGISTRATION_MESSAGES: usize = 1024;
const PENDING_REQUESTS: usize = 1024;
/// A waiting request also keeps its reply channel alive: one allocation
/// with a reply slot, counters and wakers.
const DEFERRED_REQUEST_OVERHEAD: usize = std::mem::size_of::<anyhow::Result<Pdu>>() + 512;

struct GenerationAbort {
    reason: String,
    retry: bool,
}

type AbortSlot = Arc<Mutex<Option<(u64, Sender<GenerationAbort>)>>>;

struct PduRegistrationBarrier {
    complete: bool,
    bytes: usize,
    deferred: VecDeque<(DeferredPdu, Sender<anyhow::Result<Pdu>>)>,
}

impl PduRegistrationBarrier {
    fn new() -> Self {
        Self {
            complete: false,
            bytes: 0,
            deferred: VecDeque::new(),
        }
    }

    /// A request that does not fit the budget fails on its own. The
    /// connection and the requests already waiting are unaffected.
    fn submit(
        &mut self,
        item: (Pdu, Sender<anyhow::Result<Pdu>>),
        registration_required: bool,
    ) -> Option<(Pdu, Sender<anyhow::Result<Pdu>>)> {
        if !registration_required || self.complete {
            return Some(item);
        }
        let (pdu, promise) = item;
        let budget = REGISTRATION_BYTES
            .saturating_sub(self.bytes)
            .saturating_sub(DEFERRED_REQUEST_OVERHEAD);
        let deferred = pdu.defer(budget).and_then(|deferred| {
            let bytes = deferred.retained_bytes();
            anyhow::ensure!(
                bytes <= budget,
                "requests waiting for mux registration exceed byte budget"
            );
            Ok((deferred, bytes))
        });
        match deferred {
            Ok((deferred, bytes)) => {
                self.bytes += bytes + DEFERRED_REQUEST_OVERHEAD;
                self.deferred.push_back((deferred, promise));
            }
            Err(err) => {
                let _ = promise.try_send(Err(err));
            }
        }
        None
    }

    fn complete(&mut self) -> VecDeque<(DeferredPdu, Sender<anyhow::Result<Pdu>>)> {
        self.complete = true;
        self.bytes = 0;
        std::mem::take(&mut self.deferred)
    }

    fn is_complete(&self) -> bool {
        self.complete
    }

    fn fail_deferred(&mut self, reason: &str) {
        self.bytes = 0;
        for (_, promise) in std::mem::take(&mut self.deferred) {
            let _ = promise.try_send(Err(anyhow!(reason.to_string())));
        }
    }
}

impl Drop for PduRegistrationBarrier {
    fn drop(&mut self) {
        self.fail_deferred("reconnect generation ended before mux client registration completed");
    }
}

#[derive(Clone)]
pub struct Client {
    sender: Sender<ReaderMessage>,
    // Only Client handles own this sender. Last drop and explicit close both
    // wake the reader even while it is inside a partial read or a full write.
    shutdown: Sender<()>,
    abort: AbortSlot,
    attached: Arc<AtomicBool>,
    local_domain_id: Option<DomainId>,
    pub client_id: ClientId,
    client_domain_config: ClientDomainConfig,
    pub is_reconnectable: bool,
    pub is_local: bool,
    /// Authoritative lifecycle of the current transport generation. A socket
    /// becoming writable is not Ready: the mux identity and topology must be
    /// restored first.
    connection_phase: Arc<AtomicU8>,
    resume_reconnect_tx: Sender<()>,
    /// Set by `resume_reconnect` while the reconnect loop is waiting between
    /// tries: the next try comes now, the outage counted from it.
    retry_now: Arc<AtomicBool>,
    remote_server_id: Arc<RwLock<Option<String>>>,
    /// The distro id the server reported when we shook hands, if any.
    remote_os_release: Arc<RwLock<Option<String>>>,
    /// Process-unique identity of the currently attached transport.  A
    /// reconnect gets a fresh value so queued unilateral messages from the
    /// superseded reader cannot be mistaken for current server state.
    connection_generation: Arc<AtomicU64>,
    /// Set when a reconnect cycle hits an error that retrying can never fix
    /// (a codec version mismatch). The transport reconnects fine in that
    /// state, so without this the loop would cycle "Reconnecting..."
    /// forever, showing the real error only to a headless UI. The reconnect
    /// loop checks it after every dead session, surfaces it in a visible
    /// window, and stops.
    fatal_connection_error: Arc<Mutex<Option<String>>>,
    connect_transport: Arc<Mutex<Option<ConnectTransport>>>,
    /// How the proxy of an ssh host's connection ended (`Reconnectable`).
    proxy_end: Arc<Mutex<Option<ProxyEnd>>>,
    plugin_way: Arc<Mutex<Option<crate::plugin_link::PluginWay>>>,
    stored_passwords: Arc<Mutex<StoredPasswords>>,
    quic_setting: Arc<Mutex<config::SshQuic>>,
}

impl Client {
    /// Whether the next connection attempt of an ssh host may move to
    /// QUIC. The connection up now stays as it is.
    pub fn set_quic(&self, quic: config::SshQuic) {
        *self.quic_setting.lock().unwrap() = quic;
    }

    /// Have the next connection attempt sign in with `passwords`: the
    /// host's own and its jump hosts'.
    pub fn set_stored_passwords(&self, passwords: StoredPasswords) {
        // Only those kept for the way this session goes: it sends them to
        // the hosts it reaches, whatever they were kept for.
        if !self
            .stored_passwords
            .lock()
            .unwrap()
            .replace_if_same_way(passwords)
        {
            log::warn!("not giving a session passwords kept for another way there");
        }
    }

    pub fn connection_phase(&self) -> ClientConnectionPhase {
        ClientConnectionPhase::from_u8(self.connection_phase.load(Ordering::Acquire))
    }

    fn set_connection_phase(&self, phase: ClientConnectionPhase) {
        self.connection_phase.store(phase as u8, Ordering::Release);
        crate::domain::wake_thinkterm_frontend();
    }

    pub fn is_reconnecting(&self) -> bool {
        matches!(
            self.connection_phase(),
            ClientConnectionPhase::Registering
                | ClientConnectionPhase::Syncing
                | ClientConnectionPhase::Reconnecting
        )
    }

    pub fn reconnect_is_suspended(&self) -> bool {
        self.connection_phase() == ClientConnectionPhase::Suspended
    }

    /// Wake a parked reconnect loop for another round of retries, or have
    /// one still trying try again now rather than at the end of its wait.
    pub fn resume_reconnect(&self) {
        // Publish the token before waking the retry wait: a reader that
        // honors the hint must also be able to consume this request.
        let _ = self.resume_reconnect_tx.try_send(());
        self.retry_now.store(true, Ordering::Release);
    }

    pub fn remote_server_id(&self) -> Option<String> {
        self.remote_server_id.read().unwrap().clone()
    }

    /// What the server said it is running on, once the handshake completed.
    pub fn remote_os_release(&self) -> Option<String> {
        self.remote_os_release.read().unwrap().clone()
    }

    pub fn connection_generation(&self) -> u64 {
        self.connection_generation.load(Ordering::Acquire)
    }

    pub(crate) fn mark_ready(&self) {
        if self
            .connection_phase
            .compare_exchange(
                ClientConnectionPhase::Syncing as u8,
                ClientConnectionPhase::Ready as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        {
            crate::domain::wake_thinkterm_frontend();
        }
    }

    pub(crate) fn mark_attached(&self) -> anyhow::Result<()> {
        // The reader clears this slot before checking `attached`. Either
        // it sees us and reconnects, or we see it leave and can fall back.
        let generation = self.abort.lock().unwrap();
        anyhow::ensure!(
            generation.is_some()
                && !self.shutdown.is_closed()
                && !self.sender.is_closed()
                && self.connection_phase() != ClientConnectionPhase::Detached,
            BootstrapTransportError(anyhow!("connection ended before its domain could attach"))
        );
        self.attached.store(true, Ordering::Release);
        Ok(())
    }

    /// Retire this client, including an initial attach waiting on an update
    /// decision. A replacement must get a new client and registration.
    pub(crate) fn close(&self) {
        self.connect_transport.lock().unwrap().take();
        self.shutdown.close();
        self.sender.close();
        self.set_connection_phase(ClientConnectionPhase::Detached);
    }

    fn mark_registration_complete(&self) -> anyhow::Result<()> {
        let connection_generation = self.connection_generation();
        self.sender
            .try_send(ReaderMessage::RegistrationComplete {
                connection_generation,
            })
            .map_err(|_| ChannelSendError)
            .context("marking mux client registration complete")?;
        self.connection_phase
            .compare_exchange(
                ClientConnectionPhase::Registering as u8,
                ClientConnectionPhase::Syncing as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .ok();
        crate::domain::wake_thinkterm_frontend();
        Ok(())
    }

    pub(crate) fn abort_connection_generation(&self, connection_generation: u64, reason: String) {
        if let Some((generation, sender)) = &*self.abort.lock().unwrap() {
            if *generation == connection_generation {
                let _ = sender.try_send(GenerationAbort {
                    reason,
                    retry: true,
                });
            }
        }
    }
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
#[error(
    "Please install a compatible ThinkTerm/WezTerm remote mux binary on the server!\n\
     The server version is {} (codec version {}),\n\
     which is not compatible with our version \n\
     {} (codec version {}).",
    version,
    codec_vers,
    config::wezterm_version(),
    CODEC_VERSION
)]
pub struct IncompatibleVersionError {
    pub version: String,
    pub codec_vers: usize,
}

/// The host a ThinkTerm Connect domain reaches over ssh has neither
/// ThinkTerm nor WezTerm to run the mux proxy with. The attach offers to
/// install ThinkTerm there (`remote_update::offer_remote_install`).
#[derive(Error, Debug, Clone, PartialEq, Eq)]
#[error("ThinkTerm is not installed on {host}")]
pub struct RemoteMuxMissing {
    pub host: String,
}

/// The person chose not to install ThinkTerm on a host that has none. A
/// click on the host's card then reaches it with plain ssh, this once; the
/// other ways in stop here.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
#[error("ThinkTerm was not installed on {host}")]
pub struct RemoteInstallDeclined {
    pub host: String,
}

/// The host answered neither the script that looks for ThinkTerm nor
/// `thinkterm` itself (`host_shell::Found::NoAnswer`): a Windows computer
/// without it. Nothing can be installed there from here.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
#[error(
    "ThinkTerm was not found on {host}. If it is a Windows computer, install ThinkTerm there \
     and open it, then connect again"
)]
pub struct RemoteMuxNotFound {
    pub host: String,
}

/// The host has ThinkTerm, but no mux server is running there and none is
/// started over ssh (`HostShell::starts_servers`). It is not open, or keeps
/// its terminals in its window; which of the two, the host cannot always say.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
#[error(
    "No ThinkTerm session server is running on {host}. Open ThinkTerm there, then connect \
     again. If it is open already, turn on Settings > General > Session server there and \
     start it again first"
)]
pub struct RemoteMuxNotRunning {
    pub host: String,
}

/// Read until EOF. Distinguish a stalled session from an oversized reply.
pub(crate) fn read_bytes_until_closed_by(
    fd: &mut FileDescriptor,
    deadline: std::time::Instant,
    most: usize,
) -> std::io::Result<Vec<u8>> {
    use filedescriptor::{poll, pollfd, AsRawSocketDescriptor, POLLIN};
    use std::io::{Error, ErrorKind};
    let mut output = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        let left = deadline
            .checked_duration_since(std::time::Instant::now())
            .ok_or(ErrorKind::TimedOut)?;
        let mut pfd = [pollfd {
            fd: fd.as_socket_descriptor(),
            events: POLLIN,
            revents: 0,
        }];
        if poll(&mut pfd, Some(left)).map_err(Error::other)? == 0 {
            return Err(ErrorKind::TimedOut.into());
        }
        match fd.read(&mut buf) {
            Ok(0) => return Ok(output),
            Ok(len) if output.len() + len > most => {
                return Err(Error::new(ErrorKind::InvalidData, "SSH reply too large"));
            }
            Ok(len) => output.extend_from_slice(&buf[..len]),
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
}

/// The server answered an RPC with a refusal. The transport carried the
/// request and the reply; only this request was rejected. Callers that
/// keep going after a refusal downcast to this so that a transport
/// failure, which returns a different error, still stops them.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
#[error("{reason}")]
pub struct RemoteRpcError {
    pub reason: String,
}

impl RemoteRpcError {
    pub fn is_cause_of(err: &anyhow::Error) -> bool {
        err.chain()
            .any(|cause| cause.downcast_ref::<RemoteRpcError>().is_some())
    }
}

macro_rules! rpc {
    ($method_name:ident, $request_type:ident, $response_type:ident) => {
        pub async fn $method_name(&self, pdu: $request_type) -> anyhow::Result<$response_type> {
            let start = std::time::Instant::now();
            let result = self.send_pdu(Pdu::$request_type(pdu)).await;
            let elapsed = start.elapsed();
            metrics::histogram!("rpc", "method" => stringify!($method_name)).record(elapsed);
            metrics::counter!("rpc.count", "method" => stringify!($method_name)).increment(1);
            match result {
                Ok(Pdu::$response_type(res)) => Ok(res),
                Ok(Pdu::ErrorResponse(err)) => Err(RemoteRpcError { reason: err.reason }.into()),
                Ok(_) => bail!("unexpected response {:?}", result),
                Err(err) => Err(err),
            }
        }
    };

    // This variant allows omitting the request parameter; this is useful
    // in the case where the struct is empty and present only for the purpose
    // of typing the request.
    ($method_name:ident, $request_type:ident=(), $response_type:ident) => {
        #[allow(dead_code)]
        pub async fn $method_name(&self) -> anyhow::Result<$response_type> {
            let start = std::time::Instant::now();
            let result = self.send_pdu(Pdu::$request_type($request_type{})).await;
            let elapsed = start.elapsed();
            metrics::histogram!("rpc", "method" => stringify!($method_name)).record(elapsed);
            metrics::counter!("rpc.count", "method" => stringify!($method_name)).increment(1);
            match result {
                Ok(Pdu::$response_type(res)) => Ok(res),
                Ok(Pdu::ErrorResponse(err)) => Err(RemoteRpcError { reason: err.reason }.into()),
                Ok(_) => bail!("unexpected response {:?}", result),
                Err(err) => Err(err),
            }
        }
    };
}

/// Pushes for panes that have no mirror here yet, in the order they came:
/// by connection generation, remote pane id and number.
///
/// Each waits for a resync to make the mirror, which is there some round
/// trips before the resync is over. A push that comes by then finds it at
/// once. It applies the ones still waiting first: after it, they would put
/// the pane back to an older size, cursor and terminal modes, for as long as
/// the pane has nothing new to say.
#[derive(Default)]
pub(crate) struct WaitingPushes {
    joined: AtomicU64,
    line: Mutex<BTreeMap<(u64, PaneId, u64), Pdu>>,
}

impl WaitingPushes {
    fn join(&self, connection_generation: u64, pane_id: PaneId, pdu: Pdu) -> WaitingPush<'_> {
        let number = self.joined.fetch_add(1, Ordering::Relaxed);
        let place = (connection_generation, pane_id, number);
        self.line.lock().unwrap().insert(place, pdu);
        WaitingPush {
            pushes: self,
            place,
        }
    }

    /// Take out the push that has waited longest for this pane.
    fn next(&self, connection_generation: u64, pane_id: PaneId) -> Option<Pdu> {
        let mut line = self.line.lock().unwrap();
        let first = (connection_generation, pane_id, 0);
        let last = (connection_generation, pane_id, u64::MAX);
        let place = *line.range(first..=last).next()?.0;
        line.remove(&place)
    }
}

/// The place of a push in `WaitingPushes`, held by the task that waits. A
/// push nobody has applied by the time it is dropped is dropped with it.
struct WaitingPush<'a> {
    pushes: &'a WaitingPushes,
    place: (u64, PaneId, u64),
}

impl Drop for WaitingPush<'_> {
    fn drop(&mut self) {
        self.pushes.line.lock().unwrap().remove(&self.place);
    }
}

fn process_unilateral_inner(
    pane_id: PaneId,
    local_domain_id: DomainId,
    connection_generation: u64,
    decoded: DecodedPdu,
) {
    promise::spawn::spawn(async move {
        process_unilateral_inner_async(pane_id, local_domain_id, connection_generation, decoded)
            .await?;
        Ok::<(), anyhow::Error>(())
    })
    .detach();
}

async fn process_unilateral_inner_async(
    pane_id: PaneId,
    local_domain_id: DomainId,
    connection_generation: u64,
    decoded: DecodedPdu,
) -> anyhow::Result<()> {
    let mux = match Mux::try_get() {
        Some(mux) => mux,
        None => {
            // This can happen for some client scenarios; it is ok to ignore it.
            return Ok(());
        }
    };

    let client_domain = mux
        .get_domain(local_domain_id)
        .ok_or_else(|| anyhow!("no such domain {}", local_domain_id))?;
    let client_domain = client_domain
        .downcast_ref::<ClientDomain>()
        .ok_or_else(|| anyhow!("domain {} is not a ClientDomain instance", local_domain_id))?;
    if client_domain.connection_generation() != Some(connection_generation) {
        return Ok(());
    }
    let Some(inner) = client_domain.inner() else {
        return Ok(());
    };

    // Agent statuses routinely arrive before their pane's local mirror
    // exists (all through an attach). Record every one into the domain's
    // remote-keyed snapshot first — a mirror materializing later seeds
    // itself from it — and then still deliver live to a mapped pane below.
    // PaneRemoved must prune that snapshot here: the server deliberately
    // never publishes an eviction status (its PaneRemoved handler is
    // evict-only), and a retained entry would seed a *reused* remote pane
    // id with the dead pane's agent.
    // Foreground programs are retained the same way, for the same reason.
    match &decoded.pdu {
        Pdu::AgentStatusChanged(codec::AgentStatusChanged { pane_id, status }) => {
            client_domain.record_remote_agent_status(*pane_id, status.clone());
        }
        Pdu::ForegroundProgramChanged(codec::ForegroundProgramChanged { pane_id, program }) => {
            client_domain.record_remote_foreground_program(*pane_id, program.clone());
        }
        Pdu::PaneRemoved(_) => {
            client_domain.record_remote_agent_status(pane_id, None);
            client_domain.record_remote_foreground_program(pane_id, None);
        }
        _ => {}
    }

    let pdu_name = decoded.pdu.pdu_name();
    let mirror = || mux.get_pane(client_domain.remote_to_local_pane_id(pane_id)?);

    // If we get a push for a pane that we don't yet know about,
    // it means that some other client has manipulated the mux
    // topology; we need to re-sync.
    let (pane, own, _waiting) = match mirror() {
        Some(pane) => (pane, Some(decoded.pdu), None),
        None => {
            // Not for agent status or foreground programs though: the
            // server publishes those for every pane it owns, other
            // workspaces included, so unmapped is routine and implies no
            // topology change worth a resync. The value was recorded into
            // the snapshot above; the mirror seeds from it whenever it
            // materializes. Programs ending are told to every client too,
            // and a pane appearing only to event subscribers.
            if matches!(
                decoded.pdu,
                Pdu::AgentStatusChanged(_)
                    | Pdu::ForegroundProgramChanged(_)
                    | Pdu::PaneExited(_)
                    | Pdu::PaneAdded(_)
            ) {
                return Ok(());
            }
            log::debug!("got {pdu_name}, pane not found locally, resync");
            let waiting = inner
                .waiting_pushes
                .join(connection_generation, pane_id, decoded.pdu);
            client_domain.resync_for_remote_pane(pane_id).await?;
            if client_domain.connection_generation() != Some(connection_generation) {
                return Ok(());
            }
            let pane = mirror().ok_or_else(|| {
                anyhow!("remote pane id {} does not have a local pane id", pane_id)
            })?;
            (pane, None, Some(waiting))
        }
    };
    let client_pane = pane.downcast_ref::<ClientPane>().ok_or_else(|| {
        log::error!(
            "received unilateral PDU for pane {} which is \
                     not an instance of ClientPane: {}",
            pane.pane_id(),
            pdu_name
        );
        anyhow!(
            "received unilateral PDU for pane {} which is \
                     not an instance of ClientPane: {}",
            pane.pane_id(),
            pdu_name
        )
    })?;

    // The ones that waited go first. A push that had to wait is among them
    // itself, unless a later one has applied it by now.
    let mut result = Ok(());
    while let Some(earlier) = inner.waiting_pushes.next(connection_generation, pane_id) {
        result = result.and(client_pane.process_unilateral(earlier).await);
    }
    if let Some(pdu) = own {
        result = result.and(client_pane.process_unilateral(pdu).await);
    }
    result
}

/// Where a client without a domain of its own -- the CLI -- sends what the
/// server pushes, once it has asked to hear it, and which of the pushes it
/// wants. See `tap_unilateral_pdus`.
static UNILATERAL_TAP: std::sync::Mutex<Option<UnilateralSink>> = std::sync::Mutex::new(None);

enum UnilateralSink {
    Channel(Sender<Pdu>, fn(&Pdu) -> bool),
    Share(crate::share_queue::Sender),
}

impl UnilateralSink {
    fn send(&self, pdu: Pdu) -> anyhow::Result<()> {
        match self {
            Self::Channel(tap, wanted) => {
                if wanted(&pdu) && tap.try_send(pdu).is_err() {
                    log::warn!("dropping a server push nobody is reading");
                }
                Ok(())
            }
            Self::Share(tap) => tap.send(pdu),
        }
    }
}

/// Hand every PDU the server pushes to a client without a local domain
/// (the CLI's own connection) to the returned receiver, rather than drop
/// it. At most `capacity` wait unread; the rest are dropped, with a
/// warning, so a reader that stops reading cannot grow it without bound.
pub fn tap_unilateral_pdus(capacity: usize) -> Receiver<Pdu> {
    tap_unilateral_pdus_where(capacity, |_| true)
}

/// `tap_unilateral_pdus` for only the pushes `wanted` picks: the others,
/// however many, cannot crowd them out.
pub fn tap_unilateral_pdus_where(capacity: usize, wanted: fn(&Pdu) -> bool) -> Receiver<Pdu> {
    let (tx, rx) = smol::channel::bounded(capacity);
    *UNILATERAL_TAP.lock().unwrap() = Some(UnilateralSink::Channel(tx, wanted));
    rx
}

/// Share viewers may skip intermediate screen updates, but must always learn
/// the current control state and why their watch ended.
pub fn tap_share_updates() -> ShareUpdateTap {
    let (sender, receiver) = crate::share_queue::channel();
    *UNILATERAL_TAP.lock().unwrap() = Some(UnilateralSink::Share(sender));
    ShareUpdateTap { receiver }
}

pub struct ShareUpdateTap {
    receiver: crate::share_queue::Receiver,
}

impl ShareUpdateTap {
    pub async fn recv(&self) -> Result<crate::share_queue::Update, smol::channel::RecvError> {
        self.receiver.recv().await
    }

    pub fn try_recv(&self) -> Result<crate::share_queue::Update, smol::channel::TryRecvError> {
        self.receiver.try_recv()
    }

    fn release(&self, installed: &mut Option<UnilateralSink>) {
        self.receiver.close();
        if installed.as_ref().is_some_and(
            |tap| matches!(tap, UnilateralSink::Share(tap) if tap.same_channel(&self.receiver)),
        ) {
            *installed = None;
        }
    }
}

impl Drop for ShareUpdateTap {
    fn drop(&mut self) {
        self.release(&mut UNILATERAL_TAP.lock().unwrap());
    }
}

fn process_unilateral(
    local_domain_id: Option<DomainId>,
    connection_generation: u64,
    decoded: DecodedPdu,
    kitty_pending: &codec::kitty_queue::KittyFrameMailboxHandle,
) -> anyhow::Result<()> {
    let local_domain_id = match local_domain_id {
        Some(id) => id,
        None => {
            // No panes to update here. A caller that asked for the
            // server's pushes gets them; anyone else ignores them.
            if let Some(tap) = UNILATERAL_TAP.lock().unwrap().as_ref() {
                return tap.send(decoded.pdu);
            }
            log::trace!(
                "client doesn't have a real local domain, \
                 so unilateral message cannot be processed by it"
            );
            return Ok(());
        }
    };
    if let Pdu::KittyFrameSelections(snapshot) = decoded.pdu {
        if kitty_pending.post(snapshot)? {
            let pending = kitty_pending.clone();
            promise::spawn::spawn_into_main_thread(async move {
                while let Some(snapshot) = pending.next() {
                    let pane = snapshot.pane_id;
                    let decoded = DecodedPdu {
                        serial: 0,
                        pdu: Pdu::KittyFrameSelections(snapshot),
                    };
                    if let Err(err) = process_unilateral_inner_async(
                        pane,
                        local_domain_id,
                        connection_generation,
                        decoded,
                    )
                    .await
                    {
                        log::error!("processing Kitty snapshot: {err:#}");
                    }
                    smol::future::yield_now().await;
                }
            })
            .detach();
        }
        return Ok(());
    }
    match &decoded.pdu {
        Pdu::WindowWorkspaceChanged(WindowWorkspaceChanged {
            window_id,
            workspace,
        }) => {
            let window_id = *window_id;
            let workspace = workspace.to_string();
            promise::spawn::spawn_into_main_thread(async move {
                let mux = Mux::try_get().ok_or_else(|| anyhow!("no more mux"))?;
                let client_domain = mux
                    .get_domain(local_domain_id)
                    .ok_or_else(|| anyhow!("no such domain {}", local_domain_id))?;
                let client_domain =
                    client_domain
                        .downcast_ref::<ClientDomain>()
                        .ok_or_else(|| {
                            anyhow!("domain {} is not a ClientDomain instance", local_domain_id)
                        })?;
                if client_domain.connection_generation() != Some(connection_generation) {
                    return Ok(());
                }

                let local_window_id = client_domain
                    .remote_to_local_window_id(window_id)
                    .ok_or_else(|| anyhow!("no local window for remote window id {}", window_id))?;
                if let Some(mut window) = mux.get_window_mut(local_window_id) {
                    window.set_workspace(&workspace);
                }

                anyhow::Result::<()>::Ok(())
            })
            .detach();

            return Ok(());
        }
        Pdu::WindowTitleChanged(WindowTitleChanged { window_id, title }) => {
            let title = title.to_string();
            let window_id = *window_id;
            promise::spawn::spawn_into_main_thread(async move {
                let mux = Mux::try_get().ok_or_else(|| anyhow!("no more mux"))?;
                let client_domain = mux
                    .get_domain(local_domain_id)
                    .ok_or_else(|| anyhow!("no such domain {}", local_domain_id))?;
                let client_domain =
                    client_domain
                        .downcast_ref::<ClientDomain>()
                        .ok_or_else(|| {
                            anyhow!("domain {} is not a ClientDomain instance", local_domain_id)
                        })?;
                if client_domain.connection_generation() != Some(connection_generation) {
                    return Ok(());
                }

                client_domain.process_remote_window_title_change(window_id, title);
                anyhow::Result::<()>::Ok(())
            })
            .detach();
            return Ok(());
        }
        Pdu::RenameWorkspace(RenameWorkspace {
            old_workspace,
            new_workspace,
        }) => {
            let old_workspace = old_workspace.to_string();
            let new_workspace = new_workspace.to_string();
            promise::spawn::spawn_into_main_thread(async move {
                let mux = Mux::try_get().ok_or_else(|| anyhow!("no more mux"))?;
                let domain = mux
                    .get_domain(local_domain_id)
                    .ok_or_else(|| anyhow!("no such domain {}", local_domain_id))?;
                let domain = domain.downcast_ref::<ClientDomain>().ok_or_else(|| {
                    anyhow!("domain {} is not a ClientDomain instance", local_domain_id)
                })?;
                if domain.connection_generation() != Some(connection_generation) {
                    return Ok(());
                }
                log::debug!("got a rename {old_workspace} -> {new_workspace}");
                mux.rename_workspace(&old_workspace, &new_workspace);
                anyhow::Result::<()>::Ok(())
            })
            .detach();
            return Ok(());
        }
        Pdu::TabTitleChanged(TabTitleChanged { tab_id, title }) => {
            let title = title.to_string();
            let tab_id = *tab_id;
            promise::spawn::spawn_into_main_thread(async move {
                let mux = Mux::try_get().ok_or_else(|| anyhow!("no more mux"))?;
                let client_domain = mux
                    .get_domain(local_domain_id)
                    .ok_or_else(|| anyhow!("no such domain {}", local_domain_id))?;
                let client_domain =
                    client_domain
                        .downcast_ref::<ClientDomain>()
                        .ok_or_else(|| {
                            anyhow!("domain {} is not a ClientDomain instance", local_domain_id)
                        })?;
                if client_domain.connection_generation() != Some(connection_generation) {
                    return Ok(());
                }

                client_domain.process_remote_tab_title_change(tab_id, title);
                anyhow::Result::<()>::Ok(())
            })
            .detach();
            return Ok(());
        }
        Pdu::ThinkTermTreeState(_) => {
            // Another device (or this one) changed the server's sidebar tree.
            // Hand the whole thing to the GUI, which merges it with this
            // device's own view state.
            let Pdu::ThinkTermTreeState(state) = decoded.pdu else {
                unreachable!("matched ThinkTermTreeState above");
            };
            promise::spawn::spawn_into_main_thread(async move {
                let mux = Mux::try_get().ok_or_else(|| anyhow!("no more mux"))?;
                let domain = mux
                    .get_domain(local_domain_id)
                    .ok_or_else(|| anyhow!("no such domain {}", local_domain_id))?;
                let domain = domain
                    .downcast_ref::<ClientDomain>()
                    .ok_or_else(|| anyhow!("domain {} is not a ClientDomain", local_domain_id))?;
                if domain.connection_generation() != Some(connection_generation) {
                    return Ok(());
                }
                crate::domain::deliver_thinkterm_tree(domain.client_domain_config(), state.tree);
                anyhow::Result::<()>::Ok(())
            })
            .detach();
            return Ok(());
        }
        Pdu::ThinkTermSessionState(_) => {
            let Pdu::ThinkTermSessionState(state) = decoded.pdu else {
                unreachable!("matched ThinkTermSessionState above");
            };
            promise::spawn::spawn_into_main_thread(async move {
                let mux = Mux::try_get().ok_or_else(|| anyhow!("no more mux"))?;
                let domain = mux
                    .get_domain(local_domain_id)
                    .ok_or_else(|| anyhow!("no such domain {}", local_domain_id))?;
                let domain = domain
                    .downcast_ref::<ClientDomain>()
                    .ok_or_else(|| anyhow!("domain {} is not a ClientDomain", local_domain_id))?;
                if domain.connection_generation() != Some(connection_generation) {
                    return Ok(());
                }
                crate::domain::deliver_thinkterm_session(
                    domain.domain_name(),
                    connection_generation,
                    state,
                );
                anyhow::Result::<()>::Ok(())
            })
            .detach();
            return Ok(());
        }
        Pdu::ClientViewportState(_) => {
            let Pdu::ClientViewportState(state) = decoded.pdu else {
                unreachable!("matched ClientViewportState above");
            };
            promise::spawn::spawn_into_main_thread(async move {
                let mux = Mux::try_get().ok_or_else(|| anyhow!("no more mux"))?;
                let domain = mux
                    .get_domain(local_domain_id)
                    .ok_or_else(|| anyhow!("no such domain {}", local_domain_id))?;
                let domain = domain
                    .downcast_ref::<ClientDomain>()
                    .ok_or_else(|| anyhow!("domain {} is not a ClientDomain", local_domain_id))?;
                // Not the strict generation check of the other arms: this
                // state is pushed right after the handshake, before the
                // attach has built the inner that would carry a generation.
                if !domain.accepts_connection_generation(connection_generation) {
                    return Ok(());
                }
                domain.process_remote_viewport_state(state);
                anyhow::Result::<()>::Ok(())
            })
            .detach();
            return Ok(());
        }
        Pdu::FrontendAccessState(_) => {
            let Pdu::FrontendAccessState(state) = decoded.pdu else {
                unreachable!("matched FrontendAccessState above");
            };
            promise::spawn::spawn_into_main_thread(async move {
                let mux = Mux::try_get().ok_or_else(|| anyhow!("no more mux"))?;
                let domain = mux
                    .get_domain(local_domain_id)
                    .ok_or_else(|| anyhow!("no such domain {}", local_domain_id))?;
                let domain = domain
                    .downcast_ref::<ClientDomain>()
                    .ok_or_else(|| anyhow!("domain {} is not a ClientDomain", local_domain_id))?;
                // Not the strict generation check of the other arms: this
                // state is pushed right after the handshake, before the
                // attach has built the inner that would carry a generation.
                if !domain.accepts_connection_generation(connection_generation) {
                    return Ok(());
                }
                domain.process_remote_access_state(state);
                anyhow::Result::<()>::Ok(())
            })
            .detach();
            return Ok(());
        }
        // A GUI client renders from its own configuration; the server's
        // resolved palette is only for clients that have none of their own.
        Pdu::DefaultPalette(_) => {
            return Ok(());
        }
        // Only for connections that subscribed to events; a domain never does.
        Pdu::ClientJoined(_) | Pdu::ClientLeft(_) => {
            return Ok(());
        }
        Pdu::PaneLabelChanged(codec::PaneLabelChanged { pane_id, label }) => {
            let pane_id = *pane_id;
            let label = label.clone();
            promise::spawn::spawn_into_main_thread(async move {
                let mux = Mux::try_get().ok_or_else(|| anyhow!("no more mux"))?;
                let client_domain = mux
                    .get_domain(local_domain_id)
                    .ok_or_else(|| anyhow!("no such domain {}", local_domain_id))?;
                let client_domain =
                    client_domain
                        .downcast_ref::<ClientDomain>()
                        .ok_or_else(|| {
                            anyhow!("domain {} is not a ClientDomain instance", local_domain_id)
                        })?;
                if client_domain.connection_generation() != Some(connection_generation) {
                    return Ok(());
                }

                client_domain.process_remote_pane_label_change(pane_id, label);
                anyhow::Result::<()>::Ok(())
            })
            .detach();
            return Ok(());
        }
        Pdu::PageChanged(codec::PageChanged { pane_id, page }) => {
            let pane_id = *pane_id;
            let page = page.clone();
            promise::spawn::spawn_into_main_thread(async move {
                let mux = Mux::try_get().ok_or_else(|| anyhow!("no more mux"))?;
                let client_domain = mux
                    .get_domain(local_domain_id)
                    .ok_or_else(|| anyhow!("no such domain {}", local_domain_id))?;
                let client_domain =
                    client_domain
                        .downcast_ref::<ClientDomain>()
                        .ok_or_else(|| {
                            anyhow!("domain {} is not a ClientDomain instance", local_domain_id)
                        })?;
                if client_domain.connection_generation() != Some(connection_generation) {
                    return Ok(());
                }

                client_domain.process_remote_page_change(pane_id, page);
                anyhow::Result::<()>::Ok(())
            })
            .detach();
            return Ok(());
        }
        Pdu::TabResized(_) | Pdu::TabAddedToWindow(_) => {
            log::trace!("resync due to {}", decoded.pdu.pdu_name());
            promise::spawn::spawn_into_main_thread(async move {
                let mux = Mux::try_get().ok_or_else(|| anyhow!("no more mux"))?;
                let client_domain = mux
                    .get_domain(local_domain_id)
                    .ok_or_else(|| anyhow!("no such domain {}", local_domain_id))?;
                let client_domain =
                    client_domain
                        .downcast_ref::<ClientDomain>()
                        .ok_or_else(|| {
                            anyhow!("domain {} is not a ClientDomain instance", local_domain_id)
                        })?;
                if client_domain.connection_generation() != Some(connection_generation) {
                    return Ok(());
                }

                // Throttled: a burst of tab-geometry pushes (every client
                // resize fans one out per tab) must not cost one full
                // ListPanes walk per PDU.
                client_domain.resync_throttled().await
            })
            .detach();

            return Ok(());
        }
        _ => {}
    }

    if let Some(pane_id) = decoded.pdu.pane_id() {
        promise::spawn::spawn_into_main_thread(async move {
            process_unilateral_inner(pane_id, local_domain_id, connection_generation, decoded)
        })
        .detach();
    } else {
        bail!("don't know how to handle {:?}", decoded);
    }
    Ok(())
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
enum NotReconnectableError {
    #[error("Client was destroyed")]
    ClientWasDestroyed,
    #[error("connection no longer owns its domain: {0}")]
    DomainWasReplaced(String),
}

/// Did this failure come from the user dismissing an auth prompt rather than
/// from a wrong password or an unreachable host? Retrying would only ask the
/// same question again, so we park instead.
///
/// Walks the whole chain rather than just the root cause, so that adding a
/// `.context()` anywhere on the way up cannot silently disable it.
fn is_auth_cancelled(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<mux::ssh::AuthCancelledError>()
            .is_some()
    })
}

/// Did the server turn down the password kept for the host, with nobody
/// asked for another? The next attempt would send the same one.
fn is_stored_password_refused(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<mux::ssh::StoredPasswordRefused>()
            .is_some()
    })
}

fn client_thread(
    reconnectable: &mut Reconnectable,
    local_domain_id: Option<DomainId>,
    connection_generation: u64,
    rx: &mut Receiver<ReaderMessage>,
    shutdown: &Receiver<()>,
    abort: &Receiver<GenerationAbort>,
) -> anyhow::Result<()> {
    block_on(run_generation(
        client_thread_async(reconnectable, local_domain_id, connection_generation, rx),
        shutdown,
        abort,
    ))
}

async fn run_generation<T>(
    session: impl std::future::Future<Output = anyhow::Result<T>>,
    shutdown: &Receiver<()>,
    abort: &Receiver<GenerationAbort>,
) -> anyhow::Result<T> {
    // Poll control before IO: a continuously readable peer cannot starve a
    // cancellation. Dropping the losing future closes its partial frame.
    smol::future::or(
        async {
            smol::future::or(
                async {
                    let _ = shutdown.recv().await;
                    Err(NotReconnectableError::ClientWasDestroyed.into())
                },
                async {
                    match abort.recv().await {
                        Ok(GenerationAbort {
                            reason,
                            retry: true,
                        }) => bail!("reattach failed: {reason}"),
                        Ok(GenerationAbort {
                            reason,
                            retry: false,
                        }) => Err(NotReconnectableError::DomainWasReplaced(reason).into()),
                        Err(_) => std::future::pending().await,
                    }
                },
            )
            .await
        },
        session,
    )
    .await
}

async fn client_thread_async(
    reconnectable: &mut Reconnectable,
    local_domain_id: Option<DomainId>,
    connection_generation: u64,
    rx: &mut Receiver<ReaderMessage>,
) -> anyhow::Result<()> {
    client_thread_with_registration_timeout(
        reconnectable,
        local_domain_id,
        connection_generation,
        rx,
        REGISTRATION_TIMEOUT,
    )
    .await
}

async fn client_thread_with_registration_timeout(
    reconnectable: &mut Reconnectable,
    local_domain_id: Option<DomainId>,
    connection_generation: u64,
    rx: &mut Receiver<ReaderMessage>,
    timeout: Duration,
) -> anyhow::Result<()> {
    let registered = AtomicBool::new(false);
    smol::future::or(
        async {
            smol::Timer::after(timeout).await;
            if registered.load(Ordering::Acquire) {
                std::future::pending().await
            } else {
                bail!("mux registration did not complete within {timeout:?}")
            }
        },
        client_thread_registered(
            reconnectable,
            local_domain_id,
            connection_generation,
            rx,
            &registered,
        ),
    )
    .await
}

// A 0.7.3 server clears the environment and uses every entry literally.
// Provide a system search path for it, never the sender's PATH. Newer
// servers replace the whole inherited part with their own environment.
fn supply_legacy_path(pdu: &mut Pdu, windows: bool) {
    let command = match pdu {
        Pdu::SplitPane(request) => &mut request.command,
        Pdu::SpawnV2(request) => &mut request.command,
        Pdu::SpawnPaneInStack(request) => &mut request.command,
        _ => return,
    };
    let Some(command) = command else {
        return;
    };
    let env = &mut command.env;
    if env.first() != Some(&thinkterm_proto::EnvVar::HOST_BASE)
        || env.iter().any(|var| {
            var.key == b"PATH" || (windows && var.key.eq_ignore_ascii_case(b"PATH"))
        })
    {
        return;
    }
    let path = if windows {
        r"C:\Windows\System32;C:\Windows;C:\Windows\System32\WindowsPowerShell\v1.0"
    } else {
        "/usr/bin:/bin:/usr/sbin:/sbin"
    };
    env.push(thinkterm_proto::EnvVar {
        key: b"PATH".to_vec(),
        value: path.as_bytes().to_vec(),
        is_from_base_env: true,
    });
}

async fn client_thread_registered(
    reconnectable: &mut Reconnectable,
    local_domain_id: Option<DomainId>,
    connection_generation: u64,
    rx: &mut Receiver<ReaderMessage>,
    registered: &AtomicBool,
) -> anyhow::Result<()> {
    let mut next_serial = 1u64;
    let mut registration = PduRegistrationBarrier::new();
    let mut windows = false;
    let mut deferred_unilateral = VecDeque::<DeferredPdu>::new();
    let mut deferred_bytes = 0usize;
    let kitty_frames = codec::kitty_queue::KittyFrameMailbox::default();
    let kitty_pending = kitty_frames.handle();

    struct Promises {
        map: HashMap<u64, Sender<anyhow::Result<Pdu>>>,
    }

    impl Promises {
        fn fail_all(&mut self, reason: &str) {
            log::trace!("failing all promises: {}", reason);
            for (_, promise) in self.map.drain() {
                let _ = promise.try_send(Err(anyhow!("{}", reason)));
            }
        }
    }

    impl Drop for Promises {
        fn drop(&mut self) {
            self.fail_all("Client was destroyed");
        }
    }
    let mut promises = Promises {
        map: HashMap::new(),
    };

    let mut stream = reconnectable.take_stream().unwrap();
    let incoming_payload_limit = reconnectable.incoming_payload_limit;

    // Application-level keepalive: a transport that died without an RST
    // (VPN egress rotation, sleepy NAT) otherwise hangs silently until the
    // next write. Ping after this much idle time and require the pong to
    // arrive before the following tick.
    const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
    let mut pending_ping: Option<(u64, std::time::Instant)> = None;
    // Measured from the last byte *received*. Measuring from the last loop
    // event, as this used to, let every outbound request push the deadline
    // back, so a client that kept asking and never got answered would
    // never notice.
    let mut keepalive_deadline = std::time::Instant::now() + KEEPALIVE_INTERVAL;

    let mut turns = 0usize;
    loop {
        // A stream of immediately-ready frames must still let the outer
        // registration deadline and cancellation futures run.
        turns += 1;
        if turns % 32 == 0 {
            smol::future::yield_now().await;
        }
        // At the in-flight limit, new requests stay queued, in order, until
        // replies free a slot.
        let in_flight = promises.map.len();
        let rx_msg = async {
            if in_flight >= PENDING_REQUESTS {
                std::future::pending().await
            } else {
                rx.recv().await
            }
        };
        let wait_for_read = stream
            .wait_for_readable()
            .map(|_| Ok(ReaderMessage::Readable));
        let keepalive = async {
            smol::Timer::at(keepalive_deadline).await;
            Ok(ReaderMessage::KeepaliveTick)
        };

        match smol::future::or(keepalive, smol::future::or(rx_msg, wait_for_read)).await {
            Ok(ReaderMessage::SendPdu {
                pdu,
                promise,
                registration_required,
            }) => {
                let Some((mut pdu, promise)) =
                    registration.submit((pdu, promise), registration_required)
                else {
                    continue;
                };
                let serial = next_serial;
                next_serial += 1;
                promises.map.insert(serial, promise);
                supply_legacy_path(&mut pdu, windows);
                write_pdu(&mut *stream, &pdu, serial).await?;
            }
            Ok(ReaderMessage::RegistrationComplete {
                connection_generation: completed_generation,
            }) => {
                if completed_generation != connection_generation {
                    log::debug!(
                        "ignoring registration completion for generation {completed_generation}; \
                         current generation is {connection_generation}"
                    );
                    continue;
                }
                registered.store(true, Ordering::Release);
                deferred_bytes = 0;
                for deferred in std::mem::take(&mut deferred_unilateral) {
                    process_unilateral(
                        local_domain_id,
                        connection_generation,
                        deferred.decode()?,
                        &kitty_pending,
                    )
                    .context("processing unilateral PDU buffered during registration")?;
                }
                // The registration budget already bounds these. If they push
                // the in-flight count past its limit, new requests wait.
                for (deferred, promise) in registration.complete() {
                    let serial = next_serial;
                    next_serial += 1;
                    promises.map.insert(serial, promise);
                    let mut pdu = deferred.decode()?.pdu;
                    supply_legacy_path(&mut pdu, windows);
                    write_pdu(&mut *stream, &pdu, serial).await?;
                }
            }
            Ok(ReaderMessage::KeepaliveTick) => {
                if let Some((serial, sent)) = pending_ping.take() {
                    let reason = format!(
                        "keepalive: no response to ping serial {serial} after {:?}; \
                         transport presumed dead",
                        sent.elapsed()
                    );
                    promises.fail_all(&reason);
                    anyhow::bail!("{reason}");
                }
                let serial = next_serial;
                next_serial += 1;
                pending_ping = Some((serial, std::time::Instant::now()));
                keepalive_deadline = std::time::Instant::now() + KEEPALIVE_INTERVAL;
                write_pdu(&mut *stream, &Pdu::Ping(Ping {}), serial).await?;
            }
            Ok(ReaderMessage::Readable) => {
                let bytes = AtomicU64::new(0);
                let mut counted = Counted {
                    stream: &mut *stream,
                    bytes: &bytes,
                };
                let read = with_progress(&bytes, IO_STALL_LIMIT, async {
                    if registration.is_complete() {
                        return match incoming_payload_limit {
                            Some(limit) => {
                                Pdu::decode_async_bounded(&mut counted, Some(next_serial), limit)
                                    .await
                            }
                            None => Pdu::decode_async(&mut counted, Some(next_serial)).await,
                        }
                        .map(Some);
                    }
                    let push_budget = REGISTRATION_BYTES.saturating_sub(deferred_bytes);
                    let deferred = match incoming_payload_limit {
                        Some(limit) => {
                            DeferredPdu::read_async_bounded(
                                &mut counted,
                                Some(next_serial),
                                push_budget,
                                limit,
                            )
                            .await?
                        }
                        None => {
                            DeferredPdu::read_async(&mut counted, Some(next_serial), push_budget)
                                .await?
                        }
                    };
                    if !deferred.is_push() {
                        return deferred.decode().map(Some);
                    }
                    anyhow::ensure!(
                        deferred_unilateral.len() < REGISTRATION_MESSAGES,
                        "too many pushes waiting for mux registration"
                    );
                    let cost = deferred.retained_bytes();
                    anyhow::ensure!(
                        cost <= REGISTRATION_BYTES.saturating_sub(deferred_bytes),
                        "pushes waiting for mux registration exceed byte budget"
                    );
                    deferred_bytes += cost;
                    deferred_unilateral.push_back(deferred);
                    Ok(None)
                })
                .await;
                if read.is_ok() && pending_ping.is_none() {
                    keepalive_deadline = std::time::Instant::now() + KEEPALIVE_INTERVAL;
                }
                match read {
                    Ok(None) => continue,
                    Ok(Some(decoded)) => {
                        crate::domain::wake_thinkterm_frontend();
                        // Traffic postpones the next ping, but not the
                        // verdict on one already sent: a server that keeps
                        // pushing output while never answering is still
                        // one that never answers.
                        if pending_ping.is_none() {
                            keepalive_deadline = std::time::Instant::now() + KEEPALIVE_INTERVAL;
                        }
                        log::debug!(
                            "decoded serial {} {}",
                            decoded.serial,
                            decoded.pdu.pdu_name()
                        );
                        // The server asking whether we are still here. Answered
                        // right here, before registration and off the main
                        // thread, so a stalled GUI never looks like a dead
                        // client.
                        if matches!(decoded.pdu, Pdu::Ping(_)) && decoded.serial == 0 {
                            write_pdu(&mut *stream, &Pdu::Pong(Pong {}), 0).await?;
                            continue;
                        }
                        if pending_ping.map_or(false, |(serial, _)| serial == decoded.serial) {
                            pending_ping = None;
                            keepalive_deadline = std::time::Instant::now() + KEEPALIVE_INTERVAL;
                        } else if decoded.serial == 0 {
                            if registration.is_complete() {
                                process_unilateral(
                                    local_domain_id,
                                    connection_generation,
                                    decoded,
                                    &kitty_pending,
                                )
                                .context("processing unilateral PDU from server")
                                .map_err(|e| {
                                    log::error!("processing a server notification failed");
                                    e
                                })?;
                            }
                        } else if let Some(promise) = promises.map.remove(&decoded.serial) {
                            if let Pdu::GetCodecVersionResponse(info) = &decoded.pdu {
                                // The server reports its own executable on every handshake.
                                windows = thinkterm_proto::host::windows_path(
                                    &info.executable_path.to_string_lossy(),
                                )
                                .is_some();
                            }
                            if promise.try_send(Ok(decoded.pdu)).is_err() {
                                // The requester stopped waiting — e.g. a
                                // bootstrap RPC timed out and dropped its
                                // receiver. That abandons one request, not
                                // the client: killing the connection here
                                // turned a transient handshake stall into a
                                // permanent detach. Client teardown proper is
                                // detected by the channel close below.
                                log::debug!(
                                    "response for serial {} arrived after its \
                                     requester gave up; discarding",
                                    decoded.serial
                                );
                            }
                        } else {
                            let reason = format!(
                                "got {} serial {} without a corresponding promise",
                                decoded.pdu.pdu_name(),
                                decoded.serial
                            );
                            promises.fail_all(&reason);
                            anyhow::bail!("{}", reason);
                        }
                    }
                    Err(err) => {
                        let reason = format!("Error while decoding response pdu: {:#}", err);
                        log::error!("error decoding a server response");
                        promises.fail_all(&reason);
                        return Err(err).context("Error while decoding response pdu");
                    }
                }
            }
            Err(_) => {
                return Err(NotReconnectableError::ClientWasDestroyed.into());
            }
        }
    }
}

/// Connect to a server this process has just spawned: it answers the moment
/// it binds, so watch for that rather than sleeping a guessed interval. The
/// deadline is generous because overrunning it is worse than waiting -- the
/// GUI then runs this launch's terminals in process, and only logs it.
fn connect_to_spawned_server(path: &Path) -> anyhow::Result<UnixStream> {
    const POLL: Duration = Duration::from_millis(15);
    const DEADLINE: Duration = Duration::from_secs(5);

    let started = std::time::Instant::now();
    loop {
        match UnixStream::connect(path) {
            Ok(stream) => return Ok(stream),
            Err(err) => {
                // Waiting only mends a socket that is missing or unattended.
                // A name too long to be an address, a directory we may not
                // enter, refuse as firmly in five seconds as they do now.
                let mends_itself = matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound
                        | std::io::ErrorKind::ConnectionRefused
                        | std::io::ErrorKind::Interrupted
                );
                if !mends_itself || started.elapsed() >= DEADLINE {
                    let waited = started.elapsed();
                    return Err(err).with_context(|| {
                        format!(
                            "connecting to {} after spawning the server ({waited:.1?} elapsed)",
                            path.display()
                        )
                    });
                }
                std::thread::sleep(POLL);
            }
        }
    }
}

/// Starts the server of `unix_dom` as its serve command says, with `extra`
/// arguments after it and with the umask this process started with. Returns
/// once it is spawned, with the command as run for showing; `--daemonize`
/// forks and exits at once, and how that went is logged when it has.
pub fn spawn_server(unix_dom: &UnixDomain, extra: &[&str]) -> anyhow::Result<String> {
    let mut argv = unix_dom.serve_command()?;
    argv.extend(extra.iter().map(std::ffi::OsString::from));

    let mut cmd = std::process::Command::new(&argv[0]);
    cmd.args(&argv[1..]);

    #[cfg(unix)]
    if let Some(mask) = umask::UmaskSaver::saved_umask() {
        unsafe {
            cmd.pre_exec(move || {
                libc::umask(mask);
                Ok(())
            });
        }
    }

    // The server is a console-subsystem binary; without this a console
    // window flashes every time the GUI starts it.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        cmd.creation_flags(winapi::um::winbase::CREATE_NO_WINDOW);
    }

    let running = format!("{:?}", cmd);
    log::warn!("Running: {}", running);

    let child = cmd
        .spawn()
        .with_context(|| format!("while spawning {}", running))?;
    std::thread::spawn(move || match child.wait_with_output() {
        Ok(out) => {
            // `--daemonize` returns once it has forked, so a failing status
            // is a server that never started at all: it lost the pid lock,
            // or could not bind.
            if !out.status.success() {
                log::warn!("the server we spawned exited with {}", out.status);
            }
            if let Ok(stdout) = std::str::from_utf8(&out.stdout) {
                if !stdout.is_empty() {
                    log::warn!("stdout: {}", stdout);
                }
            }
            if let Ok(stderr) = std::str::from_utf8(&out.stderr) {
                if !stderr.is_empty() {
                    log::warn!("stderr: {}", stderr);
                }
            }
        }
        Err(err) => {
            log::error!("spawn: {:#}", err);
        }
    });
    Ok(running)
}

/// Whether this runs in an ssh session on Windows. A mux server started
/// from one has its sign-in: no desktop to show a window on, and with a key
/// no way to the person's network drives. The ThinkTerm they open next would
/// take that server for its own, so none is started from there.
fn in_a_windows_ssh_session() -> bool {
    cfg!(windows) && std::env::var_os("SSH_CONNECTION").is_some()
}

pub fn unix_connect_with_retry(
    target: &UnixTarget,
    just_spawned: bool,
    max_attempts: Option<u64>,
) -> anyhow::Result<UnixStream> {
    let mut error = None;

    if just_spawned {
        // A proxy command is not a server that comes up by itself: the
        // loop below runs it afresh each pass and decides for itself.
        if let UnixTarget::Socket(path) = target {
            return connect_to_spawned_server(path);
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }

    let max_attempts = max_attempts.unwrap_or(10);

    for iter in 0..max_attempts {
        if iter > 0 {
            std::thread::sleep(std::time::Duration::from_millis(iter * 50));
        }
        match target {
            UnixTarget::Socket(path) => match UnixStream::connect(path) {
                Ok(stream) => return Ok(stream),
                Err(err) => {
                    error =
                        Some(Err(err).with_context(|| format!("connecting to {}", path.display())))
                }
            },
            UnixTarget::Proxy(argv) => {
                let mut cmd = std::process::Command::new(&argv[0]);
                cmd.args(&argv[1..]);

                let (a, b) = filedescriptor::socketpair()?;

                cmd.stdin(b.as_stdio()?);
                cmd.stdout(b.as_stdio()?);
                cmd.stderr(std::process::Stdio::inherit());
                let mut child = cmd
                    .spawn()
                    .with_context(|| format!("spawning proxy command {:?}", cmd))?;

                error.take();

                // Grace period to detect whether connection failed
                for _ in 0..5 {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            error = Some(Err(anyhow!(
                                "{:?} exited already with status {:?}",
                                cmd,
                                status
                            )));
                            continue;
                        }
                        Ok(None) => {
                            error.take();
                        }
                        Err(err) => {
                            error =
                                Some(Err(err).context(format!("spawning proxy command {:?}", cmd)));
                            continue;
                        }
                    }
                }

                if error.is_none() {
                    #[cfg(unix)]
                    unsafe {
                        use std::os::unix::io::{FromRawFd, IntoRawFd};
                        return Ok(UnixStream::from_raw_fd(a.into_raw_fd()));
                    }
                    #[cfg(windows)]
                    unsafe {
                        use std::os::windows::io::{FromRawSocket, IntoRawSocket};
                        return Ok(UnixStream::from_raw_socket(a.into_raw_socket()));
                    }
                }
            }
        }
    }

    error.expect("only get here after at least one unix fail")
}

#[async_trait(?Send)]
pub trait AsyncReadAndWrite: Unpin + AsyncRead + AsyncWrite + std::fmt::Debug + Send {
    async fn wait_for_readable(&self) -> anyhow::Result<()>;
}

#[async_trait(?Send)]
impl<T> AsyncReadAndWrite for Async<T>
where
    T: std::fmt::Debug,
    T: std::io::Write,
    T: std::io::Read,
    T: Send,
    T: async_io::IoSafe,
{
    async fn wait_for_readable(&self) -> anyhow::Result<()> {
        Ok(self.readable().await?)
    }
}

/// A stream of an SSH host's QUIC connection (`crate::quic_way`).
#[async_trait(?Send)]
impl AsyncReadAndWrite for thinkterm_quic::QuicStream {
    async fn wait_for_readable(&self) -> anyhow::Result<()> {
        Ok(self.readable().await?)
    }
}

/// Which rule produced the default unix domain.  Only the GUI-socket branch
/// is a guess: it names whatever a GUI last published, which may have died
/// between the liveness check and our connect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedVia {
    Env,
    GuiSock,
    ConfiguredDomain,
}

#[derive(Debug)]
struct Reconnectable {
    config: ClientDomainConfig,
    stream: Option<Box<dyn AsyncReadAndWrite>>,
    tls_creds: Option<GetTlsCredsResponse>,
    incoming_payload_limit: Option<usize>,
    connect_transport: Arc<Mutex<Option<ConnectTransport>>>,
    /// How a second connection to the server this one reaches is opened,
    /// for plugin frames alone (`plugin_link`): as of the last connect, and
    /// none where there is no way to open one.
    plugin_way: Arc<Mutex<Option<crate::plugin_link::PluginWay>>>,
    /// The passwords kept for an ssh host and its jump hosts, as of now: a
    /// host can be given another while this is between tries, and the next
    /// try is to use it.
    stored_passwords: Arc<Mutex<StoredPasswords>>,
    /// Whether an ssh host's connection may move to QUIC, as of now: like
    /// the passwords, changed for the next try while this is between
    /// them (`Client::set_quic`).
    quic_setting: Arc<Mutex<config::SshQuic>>,
    /// The QUIC an ssh host's connection rides when it does.
    quic: crate::quic_way::QuicClient,
    /// What runs an ssh host's commands: found on the first connect, and
    /// kept for the reconnects.
    host_shell: HostShell,
    /// How the last proxy started over ssh ended, once it has.
    proxy_end: Arc<Mutex<Option<ProxyEnd>>>,
}

/// Held by the first attach until the mux has registered and listed its
/// panes. The reader cannot reconnect yet: there is no domain inner to
/// restore. A second channel on this sign-in can still run the proxy.
pub(crate) struct SshFallback {
    session: Arc<wezterm_ssh::Session>,
    reverse_source: Option<String>,
    target: crate::quic_way::Target,
    host_shell: HostShell,
}

impl SshFallback {
    pub(crate) fn should_retry(&self, err: &anyhow::Error) -> bool {
        if err.is::<VersionHandshakeStalled>() || err.is::<crate::domain::AttachTimeout>() {
            // On a timeout the reader may still be running. Closing the
            // client looks intentional to it, so record the failure here.
            self.target.failed("mux attach timed out");
            true
        } else {
            err.is::<BootstrapTransportError>() || err.is::<ChannelSendError>()
        }
    }

    pub(crate) fn connect(
        self,
        domain_id: DomainId,
        ssh: &SshDomain,
        passwords: StoredPasswords,
        ui: &mut ConnectionUI,
    ) -> anyhow::Result<Client> {
        let mut connection =
            Reconnectable::new(ClientDomainConfig::Ssh(ssh.clone()), None, passwords);
        connection.host_shell = self.host_shell;
        // Bypass QUIC for this attempt even if another connection to the
        // same host has succeeded in the meantime. Keep the configured
        // preference for subsequent reconnects.
        if let Err(err) = connection.ssh_proxy(
            ssh,
            self.session,
            self.reverse_source,
            ProxyStart::Fallback,
            ui,
        ) {
            if ui.abandoned() {
                return Err(err);
            }
            log::info!(
                "{}: cannot reuse SSH sign-in: {}; signing in again",
                self.target.log,
                thinkterm_quic::diagnostics::failure_kind(&err)
            );
            connection.ssh_connect(ssh, true, ui, true, config::SshQuic::Off)?;
        }
        Ok(Client::new(Some(domain_id), connection))
    }
}

enum ProxyStart {
    Auto,
    Existing,
    Fallback,
}

const PROXY_OPEN_TIMEOUT: Duration = Duration::from_secs(20);

/// How much of what the proxy said on stderr is looked at once it ended.
const PROXY_SAID: usize = 4 * 1024;

/// How the proxy on the host ended, for a handshake that found only a
/// closed stream.
#[derive(Clone, Debug)]
struct ProxyEnd {
    host: String,
    /// Says, once the proxy is gone, whether it was for want of a server
    /// there.
    not_running: Receiver<bool>,
    // The transport reader and the registration task can observe EOF in
    // either order. Neither should take the only copy of the diagnostic.
    result: Arc<smol::lock::OnceCell<bool>>,
}

impl ProxyEnd {
    /// The error to give in place of the closed stream's, if this is why it
    /// closed. The proxy's last words may come just behind its end.
    async fn why(&self) -> Option<RemoteMuxNotRunning> {
        let not_running = self
            .result
            .get_or_init(|| async {
                async { self.not_running.recv().await.unwrap_or(false) }
                    .or(async {
                        smol::Timer::after(Duration::from_secs(1)).await;
                        false
                    })
                    .await
            })
            .await;
        not_running.then(|| RemoteMuxNotRunning {
            host: self.host.clone(),
        })
    }
}

async fn open_proxy_until(
    session: &wezterm_ssh::Session,
    command: &str,
    deadline: std::time::Instant,
) -> anyhow::Result<wezterm_ssh::ExecResult> {
    session
        .exec(command, None)
        .or(async {
            smol::Timer::at(deadline).await;
            // Dropping exec cannot interrupt a blocking channel open.
            session.shutdown();
            Err(crate::quic_way::ExecTimedOut.into())
        })
        .await
}

/// If QUIC wins mid-open, keep the deadline alive independently. A
/// healthy password-only session is still needed for reverse access.
async fn raced_proxy(
    session: Arc<wezterm_ssh::Session>,
    command: String,
    timeout: Duration,
) -> anyhow::Result<wezterm_ssh::ExecResult> {
    let deadline = std::time::Instant::now() + timeout;
    let (tx, rx) = smol::channel::bounded(1);
    smol::spawn(async move {
        if !tx.is_closed() {
            let result = open_proxy_until(&session, &command, deadline).await;
            // Drop an unneeded channel, never the deadline of an open
            // already in progress.
            let _ = tx.try_send(result);
        }
    })
    .detach();
    rx.recv().await?
}

struct ConnectTransport {
    /// Shared, never cloned: a `wezterm_ssh::Session` clone that is dropped
    /// tells the session it may end once no channel is open on it. Over
    /// QUIC nothing else runs on this session, so a copy handed out for a
    /// moment (`Client::verified_connect_session`) would end it.
    session: Arc<wezterm_ssh::Session>,
    live: Arc<AtomicBool>,
    command: String,
    source: String,
    /// Kept beside QUIC: where to say that a channel on the session did
    /// not open in time, which ends QUIC too (`quic_way::watch_kept_session`).
    /// None where the session carries the mux connection itself, whose end
    /// is this one's.
    suspect: Option<smol::channel::Sender<()>>,
}

impl std::fmt::Debug for ConnectTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ConnectTransport(..)")
    }
}

impl Drop for ConnectTransport {
    fn drop(&mut self) {
        self.live.store(false, Ordering::Release);
    }
}

/// A channel opener obtained only from the authenticated, currently attached
/// Connect transport. It cannot be reconstructed from a PDU or configuration.
#[derive(Clone)]
pub struct VerifiedConnectSession {
    session: Arc<wezterm_ssh::Session>,
    live: std::sync::Weak<AtomicBool>,
    command: String,
    source: String,
    suspect: Option<smol::channel::Sender<()>>,
}

impl VerifiedConnectSession {
    pub fn is_alive(&self) -> bool {
        self.live
            .upgrade()
            .is_some_and(|live| live.load(Ordering::Acquire))
    }

    pub fn source(&self) -> &str {
        &self.source
    }

    pub async fn open_reverse_channel(&self) -> anyhow::Result<Box<dyn AsyncReadAndWrite>> {
        anyhow::ensure!(self.is_alive(), "Connect session is no longer available");
        let exec = self
            .session
            .exec(&self.command, None)
            .or(async {
                smol::Timer::after(Duration::from_secs(5)).await;
                // Taken for a session that died with nothing on it to
                // show so: kept beside QUIC, it is signed in again.
                if let Some(suspect) = &self.suspect {
                    // The worker may be inside the backend's channel open.
                    // Dropping the session only queues a message behind it.
                    self.session.shutdown();
                    let _ = suspect.try_send(());
                }
                bail!("opening the Connect reverse channel timed out")
            })
            .await?;
        anyhow::ensure!(self.is_alive(), "Connect session is no longer available");
        let mut stderr = Async::new(SshStream {
            stdin: exec.stderr.try_clone()?,
            stdout: exec.stderr,
        })?;
        // Each direction on the descriptor it uses: `Async` makes that one
        // nonblocking and waits on it. A write that blocks here would pass
        // every deadline and hold the output guard, which Revoke needs.
        let reader = Async::new(SshStream {
            stdin: exec.stdout.try_clone()?,
            stdout: exec.stdout,
        })?;
        let writer = Async::new(SshStream {
            stdin: exec.stdin.try_clone()?,
            stdout: exec.stdin,
        })?;
        let (stop, stopped) = bounded::<()>(1);
        let state = Arc::new(ReverseChannelState {
            failed: AtomicBool::new(false),
            wake: futures::task::AtomicWaker::new(),
        });
        let worker_state = Arc::clone(&state);
        smol::spawn(async move {
            let result: std::io::Result<()> = async {
                let mut remaining = 4096;
                let mut buffer = [0; 512];
                loop {
                    let count = stderr.read(&mut buffer).await?;
                    if count == 0 {
                        return Ok(());
                    }
                    if count > remaining {
                        return Err(std::io::ErrorKind::InvalidData.into());
                    }
                    remaining -= count;
                }
            }
            .or(async {
                let _ = stopped.recv().await;
                Ok(())
            })
            .await;
            if result.is_err() {
                worker_state.failed.store(true, Ordering::Release);
                worker_state.wake.wake();
            }
        })
        .detach();
        Ok(Box::new(ReverseSshStream {
            reader,
            writer,
            child: Box::new(exec.child),
            stop,
            state,
        }))
    }
}

struct ReverseChannelState {
    failed: AtomicBool,
    wake: futures::task::AtomicWaker,
}

struct ReverseSshStream {
    reader: Async<SshStream>,
    writer: Async<SshStream>,
    child: Box<wezterm_ssh::SshChildProcess>,
    stop: Sender<()>,
    state: Arc<ReverseChannelState>,
}

impl std::fmt::Debug for ReverseSshStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReverseSshStream(..)")
    }
}

impl AsyncRead for ReverseSshStream {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buffer: &mut [u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        self.state.wake.register(cx.waker());
        if self.state.failed.load(Ordering::Acquire) {
            return std::task::Poll::Ready(Err(std::io::ErrorKind::InvalidData.into()));
        }
        std::pin::Pin::new(&mut self.reader).poll_read(cx, buffer)
    }
}

impl AsyncWrite for ReverseSshStream {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buffer: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        self.state.wake.register(cx.waker());
        if self.state.failed.load(Ordering::Acquire) {
            return std::task::Poll::Ready(Err(std::io::ErrorKind::InvalidData.into()));
        }
        std::pin::Pin::new(&mut self.writer).poll_write(cx, buffer)
    }
    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.writer).poll_flush(cx)
    }
    fn poll_close(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.writer).poll_close(cx)
    }
}

#[async_trait(?Send)]
impl AsyncReadAndWrite for ReverseSshStream {
    async fn wait_for_readable(&self) -> anyhow::Result<()> {
        Ok(self.reader.readable().await?)
    }
}

impl Drop for ReverseSshStream {
    fn drop(&mut self) {
        self.stop.close();
        let _ = portable_pty::ChildKiller::kill(self.child.as_mut());
    }
}

struct SshStream {
    stdin: FileDescriptor,
    stdout: FileDescriptor,
}

/// What a program reads and what it writes, as the one stream of a
/// connection carried through it.
pub(crate) fn paired_stream(
    stdin: FileDescriptor,
    stdout: FileDescriptor,
) -> anyhow::Result<Box<dyn AsyncReadAndWrite>> {
    Ok(Box::new(Async::new(SshStream { stdin, stdout })?))
}

unsafe impl async_io::IoSafe for SshStream {}

impl std::fmt::Debug for SshStream {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::result::Result<(), std::fmt::Error> {
        write!(fmt, "SshStream {{...}}")
    }
}

#[cfg(unix)]
impl AsFd for SshStream {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.stdout.as_fd()
    }
}

#[cfg(unix)]
impl AsRawFd for SshStream {
    fn as_raw_fd(&self) -> RawFd {
        self.stdout.as_raw_fd()
    }
}

#[cfg(windows)]
impl AsRawSocket for SshStream {
    fn as_raw_socket(&self) -> RawSocket {
        self.stdout.as_raw_socket()
    }
}

#[cfg(windows)]
impl AsSocket for SshStream {
    fn as_socket(&self) -> BorrowedSocket {
        self.stdout.as_socket()
    }
}

impl Read for SshStream {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, std::io::Error> {
        self.stdout.read(buf)
    }
}

impl Write for SshStream {
    fn write(&mut self, buf: &[u8]) -> Result<usize, std::io::Error> {
        self.stdin.write(buf)
    }
    fn flush(&mut self) -> Result<(), std::io::Error> {
        self.stdin.flush()
    }
}

impl Reconnectable {
    fn new(
        config: ClientDomainConfig,
        stream: Option<Box<dyn AsyncReadAndWrite>>,
        stored_passwords: StoredPasswords,
    ) -> Self {
        let quic_setting = match &config {
            ClientDomainConfig::Ssh(ssh) => ssh.quic,
            _ => config::SshQuic::Off,
        };
        Self {
            stored_passwords: Arc::new(Mutex::new(stored_passwords)),
            config,
            stream,
            tls_creds: None,
            incoming_payload_limit: None,
            connect_transport: Arc::new(Mutex::new(None)),
            plugin_way: Arc::new(Mutex::new(None)),
            quic_setting: Arc::new(Mutex::new(quic_setting)),
            quic: Default::default(),
            host_shell: HostShell::default(),
            proxy_end: Arc::new(Mutex::new(None)),
        }
    }

    fn stored_passwords(&self) -> StoredPasswords {
        self.stored_passwords.lock().unwrap().clone()
    }

    fn tls_creds_path(&self) -> anyhow::Result<PathBuf> {
        let path = config::pki_dir()?.join(self.config.name());
        std::fs::create_dir_all(&path)?;
        Ok(path)
    }

    fn tls_creds_ca_path(&self) -> anyhow::Result<PathBuf> {
        Ok(self.tls_creds_path()?.join("ca.pem"))
    }

    fn tls_creds_cert_path(&self) -> anyhow::Result<PathBuf> {
        Ok(self.tls_creds_path()?.join("cert.pem"))
    }

    fn take_stream(&mut self) -> Option<Box<dyn AsyncReadAndWrite>> {
        self.stream.take()
    }

    fn is_local(&mut self) -> bool {
        matches!(&self.config, ClientDomainConfig::Unix(_))
    }

    fn is_local_session_host(&self) -> bool {
        self.config.is_local_session_host()
    }

    fn reconnectable(&mut self) -> bool {
        match &self.config {
            // The session server of this machine: it exits when a newer
            // build takes its panes over (same runtime id, the client
            // rebinds) and it can crash (a replacement, restored from the
            // saved layout). Any other unix domain only goes away when its
            // server dies, and respawning one would not bring the tabs back.
            ClientDomainConfig::Unix(unix) => unix.local_session_host,
            ClientDomainConfig::Tls(_) => true,
            // An ssh transport dies whenever the network path changes
            // (VPN egress rotation, sleep/wake, flaky wifi); the remote mux
            // server is typically still alive, so reconnect and reattach.
            // A user-initiated detach surfaces as ClientWasDestroyed rather
            // than an IO error, so it never reaches the reconnect loop, and
            // any auth prompts are handled by the ConnectionUI just like the
            // initial connect.
            ClientDomainConfig::Ssh(_) => true,
        }
    }

    /// A dropped ssh transport surfaces as a plain EOF on the channel, which
    /// is indistinguishable from a deliberate server-side close; since the
    /// common case by far is a network-level drop, we still reconnect. The
    /// reconnect UI is cancellable for the rare deliberate-shutdown case.
    fn reconnect_on_eof(&self) -> bool {
        match &self.config {
            ClientDomainConfig::Ssh(_) => true,
            // EOF is how a handoff or a crash of the local session server
            // shows up.
            ClientDomainConfig::Unix(unix) => unix.local_session_host,
            ClientDomainConfig::Tls(_) => false,
        }
    }

    fn connect(
        &mut self,
        initial: bool,
        ui: &mut ConnectionUI,
        no_auto_start: bool,
    ) -> anyhow::Result<()> {
        // A new attempt may use QUIC and have no SSH proxy at all.
        self.proxy_end.lock().unwrap().take();
        match self.config.clone() {
            ClientDomainConfig::Unix(unix_dom) => {
                self.unix_connect(unix_dom, initial, ui, no_auto_start)
            }
            ClientDomainConfig::Tls(tls) => self.tls_connect(tls, initial, ui),
            ClientDomainConfig::Ssh(ssh) => {
                let quic = *self.quic_setting.lock().unwrap();
                self.ssh_connect(&ssh, initial, ui, no_auto_start, quic)
                    .map(drop)
            }
        }
    }

    /// Build a command that runs a compatible mux binary on the remote system.
    /// We can't simply derive this from the current executable because
    /// we are being asked to produce a path for the remote system and
    /// we don't really know anything about it.
    /// `path` comes from the SshDoman::remote_wezterm_path option; if set
    /// then the user has told us where to look, and it is used as it is.
    /// Otherwise the host is asked for its own, the way `shell` takes it.
    fn remote_mux_command(shell: HostShell, path: &Option<String>, args: &str) -> String {
        match path {
            Some(path) => format!("{path} {args}"),
            None => shell.command(args),
        }
    }

    /// The command that asks the host's mux server to let `client_key` (a
    /// public key, in hex) in over QUIC (`crate::quic_way`).
    fn quic_creds_command(
        shell: HostShell,
        path: &Option<String>,
        auto_start: bool,
        client_key: &str,
    ) -> String {
        // Hex, so nothing in it means anything to a shell.
        debug_assert!(client_key.bytes().all(|b| b.is_ascii_hexdigit()));
        Self::remote_mux_command(
            shell,
            path,
            &format!(
                "cli --prefer-mux{} quic-creds --client-key {client_key}",
                if auto_start { "" } else { " --no-auto-start" }
            ),
        )
    }

    fn ssh_connect(
        &mut self,
        ssh_dom: &SshDomain,
        initial: bool,
        ui: &mut ConnectionUI,
        no_auto_start: bool,
        quic_setting: config::SshQuic,
    ) -> anyhow::Result<Option<SshFallback>> {
        let mut ssh_config = mux::ssh::ssh_domain_to_ssh_config(ssh_dom)?;
        let reverse_source = ssh_config
            .get("user")
            .zip(ssh_config.get("hostname"))
            .map(|(user, host)| {
                format!(
                    "{}@{}:{}",
                    user,
                    host,
                    ssh_config.get("port").map(String::as_str).unwrap_or("22")
                )
            })
            .filter(|source| {
                source.len() <= 256
                    && thinkterm_reverse_access::protocol::display_text(source, 256) == *source
            });

        // QUIC, where the host may have it (`crate::quic_way`): first the
        // way back the server gave last time, without signing in again.
        let quic_target = crate::quic_way::target(
            quic_setting,
            crate::quic_way::over_tailnet(),
            ssh_dom,
            &ssh_config,
        );
        if quic_target.is_some() {
            // Native SSH packet traces can dump the quic-creds command,
            // its key and the reply before we can redact them.
            ssh_config.remove("wezterm_ssh_verbose");
            // Its session may be kept beside QUIC, with nothing else on it.
            crate::quic_way::keep_alive(&mut ssh_config);
        }
        // The reconnect loop reports the sessions it saw. A leftover
        // transport is no evidence that a mux session was ever usable.
        self.quic
            .connection_ended(crate::quic_way::MuxSession::Abandoned);
        use crate::quic_way::{OverSsh, Redial};
        // A sign-in that needs nobody may be made beside it, should it take
        // long (`QuicClient::redial`).
        let redial = quic_target.as_ref().map(|target| {
            let ssh_config = ssh_config.clone();
            self.quic
                .redial(target, move || mux::ssh::ssh_sign_in_unattended(ssh_config))
        });
        let (signed_in, ask_over_ssh) = match redial {
            Some(Redial::Connected(stream, dialed)) => {
                ui.output_str("Connected over QUIC\n");
                self.stream.replace(Box::new(stream));
                *self.plugin_way.lock().unwrap() =
                    Some(crate::plugin_link::PluginWay::Quic(dialed));
                return Ok(None);
            }
            Some(Redial::SignedIn(signed_in)) => (signed_in, true),
            // As they stand now: see `Client::set_stored_passwords`.
            redial => (
                ssh_connect_with_ui_and_password_and_events(
                    ssh_config.clone(),
                    ui,
                    self.stored_passwords(),
                )?,
                matches!(redial, Some(Redial::AskOverSsh)),
            ),
        };
        self.quic
            .signed_in_as(&signed_in.session, signed_in.asked, &ssh_config);
        // What the session says from here on is only heard where it is
        // kept beside QUIC (`quic_way::watch_kept_session`).
        let mux::ssh::SignedIn {
            session,
            mut events,
            ..
        } = signed_in;
        let mut sess = Arc::new(session);
        // A host with no mux binary would answer the proxy only with
        // "command not found" and a closed stream. Asked first, that case is
        // told apart, and the attach can offer to install ThinkTerm; so is a
        // shell that reads our command another way. Only the default command
        // is probed: a configured path or proxy command is the person's own,
        // and a reconnect has already been through this.
        if initial
            && ssh_dom.override_proxy_command.is_none()
            && ssh_dom.remote_wezterm_path.is_none()
        {
            let host = || ssh_dom.remote_address.clone();
            match host_shell::look(&sess) {
                Found::Here(shell) => self.host_shell = shell,
                Found::Missing => return Err(RemoteMuxMissing { host: host() }.into()),
                Found::NoAnswer => return Err(RemoteMuxNotFound { host: host() }.into()),
                Found::Unsaid => {}
            }
        }
        let shell = self.host_shell;
        let auto_start = (initial || !no_auto_start) && shell.starts_servers();
        let start = if auto_start {
            ProxyStart::Auto
        } else {
            ProxyStart::Existing
        };
        // A redial that went unanswered asks over SSH too: a server that
        // went away without a word (killed, or its machine restarted) is
        // only found out about this way (`QuicClient::over_ssh`).
        if let Some(target) = quic_target
            .as_ref()
            .filter(|target| ask_over_ssh && target.may_try())
        {
            ui.output_str("Trying QUIC\n");
            let path = &ssh_dom.remote_wezterm_path;
            // Should QUIC take long, the proxy is started beside it, on the
            // same session.
            let proxy = Self::proxy_command(shell, ssh_dom, &start);
            // A host signed in to with a password alone keeps its session
            // for ThinkTerm Connect (below), which a reconnect without SSH
            // would not have: it signs in each time, as it always has.
            match self.quic.over_ssh(
                &sess,
                |client_key| Self::quic_creds_command(shell, path, auto_start, client_key),
                target,
                || raced_proxy(Arc::clone(&sess), proxy.clone(), PROXY_OPEN_TIMEOUT),
            ) {
                Ok(OverSsh::Quic(stream, dialed)) => {
                    ui.output_str("Connected over QUIC\n");
                    self.stream.replace(Box::new(stream));
                    let session = sess;
                    let fallback = initial.then(|| SshFallback {
                        session: Arc::clone(&session),
                        reverse_source: reverse_source.clone(),
                        target: target.clone(),
                        host_shell: shell,
                    });
                    if self.quic.signed_in(&session) {
                        if let Some(source) = reverse_source {
                            // Kept open beside QUIC, for Connect alone. Its
                            // end ends QUIC too, and the reconnect that
                            // follows keeps another.
                            let live = Arc::new(AtomicBool::new(true));
                            let (suspect, suspected) = smol::channel::bounded(1);
                            crate::quic_way::watch_kept_session(
                                events,
                                suspected,
                                Arc::downgrade(&live),
                                dialed.clone(),
                            );
                            *self.connect_transport.lock().unwrap() = Some(ConnectTransport {
                                session,
                                live,
                                command: Self::remote_mux_command(
                                    shell,
                                    path,
                                    "cli --prefer-mux --no-auto-start connect-reverse-proxy",
                                ),
                                source,
                                suspect: Some(suspect),
                            });
                        }
                    }
                    *self.plugin_way.lock().unwrap() =
                        Some(crate::plugin_link::PluginWay::Quic(dialed));
                    return Ok(fallback);
                }
                Ok(OverSsh::Ssh(exec)) => {
                    // Over SSH, the session's own end is the mux
                    // connection's.
                    drop(events);
                    ui.output_str(&format!("Running: {}\n", proxy));
                    self.proxy_over(ssh_dom, sess, reverse_source, exec)?;
                    return Ok(None);
                }
                Ok(OverSsh::Neither) => {}
                Err(crate::quic_way::ExecTimedOut) => {
                    // The session went with the request that hung on it.
                    ui.output_str(
                        "The SSH channel timed out; \
                         signing in again to go on over SSH\n",
                    );
                    let signed_in = ssh_connect_with_ui_and_password_and_events(
                        ssh_config.clone(),
                        ui,
                        self.stored_passwords(),
                    )?;
                    self.quic
                        .signed_in_as(&signed_in.session, signed_in.asked, &ssh_config);
                    (sess, events) = (Arc::new(signed_in.session), signed_in.events);
                }
            }
        }
        // Over SSH, the session's own end is the mux connection's.
        drop(events);
        self.ssh_proxy(ssh_dom, sess, reverse_source, start, ui)?;
        Ok(None)
    }

    /// The command that runs the proxy to the host's mux server, as
    /// `start` says it may be started.
    fn proxy_command(shell: HostShell, ssh_dom: &SshDomain, start: &ProxyStart) -> String {
        if let Some(cmd) = ssh_dom.override_proxy_command.clone() {
            return cmd;
        }
        let existing = matches!(start, ProxyStart::Existing) || !shell.starts_servers();
        Self::remote_mux_command(
            shell,
            &ssh_dom.remote_wezterm_path,
            if existing {
                "cli --prefer-mux --no-auto-start proxy"
            } else {
                "cli --prefer-mux proxy"
            },
        )
    }

    fn ssh_proxy(
        &mut self,
        ssh_dom: &SshDomain,
        sess: Arc<wezterm_ssh::Session>,
        reverse_source: Option<String>,
        start: ProxyStart,
        ui: &ConnectionUI,
    ) -> anyhow::Result<()> {
        let cmd = Self::proxy_command(self.host_shell, ssh_dom, &start);
        ui.output_str(&format!("Running: {}\n", cmd));
        log::debug!("starting the SSH proxy");

        let exec = smol::block_on(open_proxy_until(
            &sess,
            &cmd,
            std::time::Instant::now() + PROXY_OPEN_TIMEOUT,
        ))
        .context("opening the SSH proxy channel")?;
        self.proxy_over(ssh_dom, sess, reverse_source, exec)
    }

    /// Carries the mux connection over `exec`, the proxy running on `sess`.
    fn proxy_over(
        &mut self,
        ssh_dom: &SshDomain,
        sess: Arc<wezterm_ssh::Session>,
        reverse_source: Option<String>,
        exec: wezterm_ssh::ExecResult,
    ) -> anyhow::Result<()> {
        let password_only = self.quic.signed_in(&sess);
        let mut stderr = exec.stderr;
        let (ended, end) = bounded(1);
        let asked_for_one_running = !self.host_shell.starts_servers();
        std::thread::spawn(move || {
            // The fallback may run a user-supplied command. Its diagnostics
            // can include the command itself, paths and login information:
            // only at Debug.
            let mut buf = [0u8; 1024];
            let mut said = Vec::new();
            while let Ok(len) = stderr.read(&mut buf) {
                if len == 0 {
                    break;
                }
                log::debug!(
                    "SSH proxy stderr: {:?}",
                    String::from_utf8_lossy(&buf[..len])
                );
                said.extend_from_slice(&buf[..len]);
                said.drain(..said.len().saturating_sub(PROXY_SAID));
            }
            let _ = ended.try_send(thinkterm_proto::host::says_not_running(
                &String::from_utf8_lossy(&said),
                asked_for_one_running,
            ));
        });
        *self.proxy_end.lock().unwrap() = Some(ProxyEnd {
            host: ssh_dom.remote_address.clone(),
            not_running: end,
            result: Arc::default(),
        });

        // This is a bit gross, but it helps to surface errors in running
        // the proxy, and prevents us from hanging forever after the process
        // has died
        let mut child = exec.child;
        std::thread::spawn(move || match child.wait() {
            Err(_) => log::error!("waiting for SSH proxy failed"),
            Ok(status) if !status.success() => log::error!("SSH proxy exited with status {}", status.exit_code()),
            _ => {}
        });

        self.stream.replace(paired_stream(exec.stdin, exec.stdout)?);
        // Another channel of this session reaches the same server: the one
        // just reached, so it is never started for it.
        *self.plugin_way.lock().unwrap() = Some(crate::plugin_link::PluginWay::Ssh {
            session: (*sess).clone(),
            command: match ssh_dom.override_proxy_command.clone() {
                Some(command) => command,
                None => Self::remote_mux_command(
                    self.host_shell,
                    &ssh_dom.remote_wezterm_path,
                    "cli --prefer-mux --no-auto-start proxy",
                ),
            },
        });
        if let Some(source) =
            reverse_source.filter(|_| ssh_dom.override_proxy_command.is_none() && password_only)
        {
            *self.connect_transport.lock().unwrap() = Some(ConnectTransport {
                session: sess,
                live: Arc::new(AtomicBool::new(true)),
                command: Self::remote_mux_command(
                    self.host_shell,
                    &ssh_dom.remote_wezterm_path,
                    "cli --prefer-mux --no-auto-start connect-reverse-proxy",
                ),
                source,
                suspect: None,
            });
        }
        Ok(())
    }

    fn unix_connect(
        &mut self,
        unix_dom: UnixDomain,
        initial: bool,
        ui: &mut ConnectionUI,
        no_auto_start: bool,
    ) -> anyhow::Result<()> {
        let target = unix_dom.target();
        ui.output_str(&format!("Connect to {:?}\n", target));
        log::trace!("connect to {:?}", target);

        // A socket nobody is about to bind does not begin answering while we
        // wait, so ask it once: failing here goes on to spawn the server, and
        // a domain that may not do that has nothing to wait for either. The
        // ladder is for reconnects, which someone else may be reviving.
        let would_spawn_on_failure = !no_auto_start
            && !unix_dom.no_serve_automatically
            && (initial || unix_dom.local_session_host);
        let will_spawn_on_failure = would_spawn_on_failure && !in_a_windows_ssh_session();
        let max_attempts = match &target {
            UnixTarget::Socket(_) if initial || no_auto_start || will_spawn_on_failure => Some(1),
            _ => {
                if no_auto_start {
                    Some(1)
                } else {
                    None
                }
            }
        };

        let stream = match unix_connect_with_retry(&target, false, max_attempts) {
            Ok(stream) => stream,
            Err(e) => {
                if would_spawn_on_failure && !will_spawn_on_failure {
                    log::debug!("connecting to {target:?}: {e:#}");
                    bail!(
                        "{}. Open ThinkTerm there; if it is open, turn on Settings > General > \
                         Session server and start it again",
                        thinkterm_proto::host::NOT_RUNNING
                    );
                }
                if !will_spawn_on_failure {
                    bail!("failed to connect to {:?}: {}", target, e);
                }
                // A host of this machine that stops answering is gone for
                // good; the replacement started here restores its layout.
                log::warn!(
                    "While connecting to {:?}: {}.  Will try spawning the server.",
                    target,
                    e
                );
                ui.output_str(&format!("Error: {}.  Will try spawning server.\n", e));

                let running = spawn_server(&unix_dom, &[])?;
                ui.output_str(&format!("Running: {}\n", running));
                if unix_dom.local_session_host {
                    crate::local_update::note_local_session_host_started();
                }

                unix_connect_with_retry(&target, true, None).with_context(|| {
                    format!("(after spawning server) failed to connect to {:?}", target)
                })?
            }
        };

        ui.output_str("Connected!\n");
        stream.set_read_timeout(Some(unix_dom.read_timeout))?;
        stream.set_write_timeout(Some(unix_dom.write_timeout))?;
        let stream: Box<dyn AsyncReadAndWrite> = Box::new(Async::new(stream)?);
        self.stream.replace(stream);
        *self.plugin_way.lock().unwrap() = Some(match target {
            UnixTarget::Socket(path) => crate::plugin_link::PluginWay::Unix { path },
            // Another run of the command reaches the same server.
            UnixTarget::Proxy(argv) => crate::plugin_link::PluginWay::Command { argv },
        });
        Ok(())
    }

    pub fn tls_connect(
        &mut self,
        tls_client: TlsDomainClient,
        _initial: bool,
        ui: &mut ConnectionUI,
    ) -> anyhow::Result<()> {
        openssl::init();

        // The host's SSH configuration, with the configuration of a WireGuard tunnel it goes
        // through pinned as it is now: the SSH session that fetches the credentials and the TLS
        // connection after it hold to that one, and a tunnel set up again under its name
        // meanwhile -- to another server -- is refused rather than used.
        let pinned = match tls_client.ssh_parameters().transpose()? {
            Some(params) => {
                let mut config = wezterm_ssh::Config::new();
                config.add_default_config_files();
                let host = params.host_and_port.split(':').next().unwrap_or("");
                let mut pinned = config.for_host(host);
                wezterm_ssh::pin_wireguard_revisions(&mut pinned);
                Some(pinned)
            }
            None => None,
        };
        let network = match &pinned {
            Some(config) => wezterm_ssh::Network::from_config(config)?,
            None => wezterm_ssh::Network::System,
        };
        let revision = pinned.as_ref().and_then(wezterm_ssh::wireguard_revision);

        // If we are reconnecting and already bootstrapped via SSH, let's see if
        // we can connect using those same credentials and avoid running through
        // the SSH authentication flow.
        if let Some(Ok(_)) = tls_client.ssh_parameters() {
            match self.try_connect(&tls_client, ui, network.clone(), revision) {
                Ok(stream) => {
                    self.stream.replace(stream);
                    return Ok(());
                }
                Err(err) => {
                    if let Some(ioerr) = err.root_cause().downcast_ref::<std::io::Error>() {
                        match ioerr.kind() {
                            std::io::ErrorKind::ConnectionRefused => {
                                // Server isn't up yet; let's proceed with bootstrap
                            }
                            _ => {
                                // If it is an IO error that implies that we had an issue
                                // reaching or otherwise talking to the remote host.
                                // Re-attempting the SSH bootstrap most likely will not
                                // succeed so we let this bubble up.
                                return Err(err);
                            }
                        }
                    }
                    ui.output_str(&format!(
                        "Failed to reuse creds: {:?}\nWill retry bootstrap via SSH\n",
                        err
                    ));
                }
            }
        }

        if let Some(Ok(ssh_params)) = tls_client.ssh_parameters() {
            if self.tls_creds.is_none() {
                // We need to bootstrap via an ssh session

                let mut fields = ssh_params.host_and_port.split(':');
                let host = fields
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("no host component somehow"))?;
                let port = fields.next();

                let mut ssh_config = match &pinned {
                    Some(pinned) => pinned.clone(),
                    None => {
                        let mut ssh_config = wezterm_ssh::Config::new();
                        ssh_config.add_default_config_files();
                        ssh_config.for_host(host)
                    }
                };
                if let Some(username) = &ssh_params.username {
                    ssh_config.insert("user".to_string(), username.to_string());
                }
                if let Some(port) = port {
                    ssh_config.insert("port".to_string(), port.to_string());
                }

                let sess =
                    ssh_connect_with_ui_and_password(ssh_config, ui, StoredPasswords::default())?;

                if tls_client.remote_wezterm_path.is_none() {
                    if let Found::Here(shell) = host_shell::look(&sess) {
                        self.host_shell = shell;
                    }
                }
                let shell = self.host_shell;
                let creds = ui.run_and_log_error(|| {
                    // The `tlscreds` command will start the server if needed and then
                    // obtain client credentials that we can use for tls.
                    let cmd = Self::remote_mux_command(
                        shell,
                        &tls_client.remote_wezterm_path,
                        "cli tlscreds",
                    );

                    ui.output_str(&format!("Running: {}\n", cmd));
                    let mut exec = smol::block_on(sess.exec(&cmd, None))
                        .with_context(|| format!("executing `{}` on remote host", cmd))?;

                    log::debug!("waiting for command to finish");
                    let status = exec.child.wait()?;
                    if !status.success() {
                        anyhow::bail!("{} failed", cmd);
                    }

                    drop(exec.stdin);

                    let mut stderr = exec.stderr;
                    thread::spawn(move || {
                        // stderr is ideally empty
                        let mut err = String::new();
                        let _ = stderr.read_to_string(&mut err);
                        if !err.is_empty() {
                            log::error!("remote: `{}` stderr -> `{}`", cmd, err);
                        }
                    });

                    let creds = match Pdu::decode(exec.stdout)
                        .context("reading tlscreds response")?
                        .pdu
                    {
                        Pdu::GetTlsCredsResponse(creds) => creds,
                        _ => bail!("unexpected response to tlscreds"),
                    };

                    // Save the credentials to disk, as that is currently the easiest
                    // way to get them into openssl.  Ideally we'd keep these entirely
                    // in memory.
                    std::fs::write(&self.tls_creds_ca_path()?, creds.ca_cert_pem.as_bytes())?;
                    std::fs::write(
                        &self.tls_creds_cert_path()?,
                        creds.client_cert_pem.as_bytes(),
                    )?;
                    log::info!("got TLS creds");
                    Ok(creds)
                })?;
                self.tls_creds.replace(creds);
            }
        }

        let cloned_ui = ui.clone();
        let stream = cloned_ui.run_and_log_error({
            || self.try_connect(&tls_client, ui, network, revision)
        })?;
        self.stream.replace(stream);
        Ok(())
    }

    fn try_connect(
        &mut self,
        tls_client: &TlsDomainClient,
        ui: &mut ConnectionUI,
        network: wezterm_ssh::Network,
        revision: Option<u64>,
    ) -> anyhow::Result<Box<dyn AsyncReadAndWrite>> {
        let way = TlsWay {
            client: tls_client.clone(),
            creds_cert: self.tls_creds_cert_path().ok(),
            creds_ca: self.tls_creds_ca_path().ok(),
            network,
            revision,
        };
        let stream = tls_stream(&way, &mut |said| ui.output_str(said))?;
        // Another connection made the same way reaches the same server.
        *self.plugin_way.lock().unwrap() = Some(crate::plugin_link::PluginWay::Tls(way));
        Ok(stream)
    }
}

/// What a TLS connection to a domain's server is made from, as of the last
/// one made: the domain's settings, where the credentials fetched over SSH
/// are kept for it, and the network it is on.
#[derive(Clone, Debug)]
pub struct TlsWay {
    pub(crate) client: TlsDomainClient,
    pub(crate) creds_cert: Option<PathBuf>,
    pub(crate) creds_ca: Option<PathBuf>,
    pub(crate) network: wezterm_ssh::Network,
    /// Through a WireGuard tunnel: the configuration of it the connection
    /// was set up with (`wezterm_ssh::WIREGUARD_REVISION`).
    pub(crate) revision: Option<u64>,
}

/// A TLS connection made by `way`, telling `said` how far it got.
pub(crate) fn tls_stream(
    way: &TlsWay,
    said: &mut dyn FnMut(&str),
) -> anyhow::Result<Box<dyn AsyncReadAndWrite>> {
    let tls_client = &way.client;
    let remote_address = &tls_client.remote_address;
    let remote_host_name = remote_address.split(':').next().unwrap_or(remote_address);
    let fetched = || {
        way.creds_cert
            .clone()
            .ok_or_else(|| anyhow!("no place for the TLS credentials of {remote_address}"))
    };
    let mut connector = SslConnector::builder(SslMethod::tls())?;

    let cert_file = match tls_client.pem_cert.clone() {
        Some(cert) => cert,
        None => fetched()?,
    };

    connector
        .set_certificate_file(&cert_file, SslFiletype::PEM)
        .context(format!(
            "set_certificate_file to {} for TLS client",
            cert_file.display()
        ))?;

    if let Some(chain_file) = tls_client.pem_ca.as_ref() {
        connector
            .set_certificate_chain_file(&chain_file)
            .context(format!(
                "set_certificate_chain_file to {} for TLS client",
                chain_file.display()
            ))?;
    }

    let key_file = match tls_client.pem_private_key.clone() {
        Some(key) => key,
        None => fetched()?,
    };
    connector
        .set_private_key_file(&key_file, SslFiletype::PEM)
        .context(format!(
            "set_private_key_file to {} for TLS client",
            key_file.display()
        ))?;

    fn load_cert(name: &Path) -> anyhow::Result<X509> {
        let cert_bytes = std::fs::read(name)?;
        log::trace!("loaded {}", name.display());
        Ok(X509::from_pem(&cert_bytes)?)
    }
    for name in &tls_client.pem_root_certs {
        if name.is_dir() {
            for entry in std::fs::read_dir(name)? {
                if let Ok(cert) = load_cert(&entry?.path()) {
                    connector.cert_store_mut().add_cert(cert).ok();
                }
            }
        } else {
            connector.cert_store_mut().add_cert(load_cert(name)?)?;
        }
    }

    if let Some(ca_path) = way.creds_ca.as_ref() {
        if ca_path.exists() {
            connector.cert_store_mut().add_cert(load_cert(ca_path)?)?;
        }
    }

    let connector = connector.build();
    let connector = connector
        .configure()?
        .verify_hostname(!tls_client.accept_invalid_hostnames);

    said(&format!("Connecting to {} using TLS\n", remote_address));
    // A machine the SSH that bootstrapped the domain reached another way
    // than the OS network -- through an embedded tailnet -- is reached
    // that way here too.
    let (host, port) = split_host_port(remote_address).context("invalid TLS remote address")?;
    let registered = wezterm_ssh::dial_registered(&way.network, way.revision, host, port, None);
    let stream = match registered {
        Some(dialed) => {
            let stream =
                TcpStream::from(dialed.with_context(|| format!("connecting to {}", remote_address))?);
            // Not TCP underneath, and so no delay to turn off.
            let _ = stream.set_nodelay(true);
            stream
        }
        None => {
            let stream = TcpStream::connect(remote_address)
                .with_context(|| format!("connecting to {}", remote_address))?;
            stream.set_nodelay(true)?;
            stream
        }
    };
    stream.set_write_timeout(Some(tls_client.write_timeout))?;
    stream.set_read_timeout(Some(tls_client.read_timeout))?;

    let stream = Box::new(Async::new(AsyncSslStream::new(
        connector
            .connect(
                tls_client
                    .expected_cn
                    .as_deref()
                    .unwrap_or(remote_host_name),
                stream,
            )
            .with_context(|| {
                format!(
                    "SslConnector for {} with host name {}",
                    remote_address, remote_host_name,
                )
            })?,
    ))?);
    said("TLS Connected!\n");
    Ok(stream)
}

/// `host:port` or `[v6]:port`, as `remote_address` spells it.
fn split_host_port(address: &str) -> Option<(&str, u16)> {
    let (host, port) = address.rsplit_once(':')?;
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    Some((host, port.parse().ok()?))
}

impl Client {
    fn new(local_domain_id: Option<DomainId>, mut reconnectable: Reconnectable) -> Self {
        let connect_transport = Arc::clone(&reconnectable.connect_transport);
        let proxy_end = Arc::clone(&reconnectable.proxy_end);
        let plugin_way = Arc::clone(&reconnectable.plugin_way);
        let stored_passwords = Arc::clone(&reconnectable.stored_passwords);
        let quic_setting = Arc::clone(&reconnectable.quic_setting);
        let client_domain_config = reconnectable.config.clone();
        let is_reconnectable = reconnectable.reconnectable();
        let is_local = reconnectable.is_local();
        let (sender, mut receiver) = unbounded();
        let (shutdown, shutdown_rx) = bounded(1);
        let abort: AbortSlot = Arc::new(Mutex::new(None));
        let reader_abort = Arc::clone(&abort);
        let attached = Arc::new(AtomicBool::new(false));
        let reader_attached = Arc::clone(&attached);
        let client_id = mux::client::generate_client_id();
        let reader_client_id = client_id.clone();
        let connection_phase = Arc::new(AtomicU8::new(ClientConnectionPhase::Registering as u8));
        let reader_connection_phase = Arc::clone(&connection_phase);
        let (resume_reconnect_tx, resume_reconnect_rx) = bounded::<()>(1);
        let retry_now = Arc::new(AtomicBool::new(false));
        let reader_retry_now = Arc::clone(&retry_now);
        let remote_server_id = Arc::new(RwLock::new(None));
        let remote_os_release = Arc::new(RwLock::new(None));
        let connection_generation = Arc::new(AtomicU64::new(0));
        let reader_connection_generation = Arc::clone(&connection_generation);
        let fatal_connection_error = Arc::new(Mutex::new(None));
        let reader_fatal_connection_error = Arc::clone(&fatal_connection_error);

        thread::spawn(move || {
            const BASE_INTERVAL: Duration = Duration::from_secs(1);
            const MAX_INTERVAL: Duration = Duration::from_secs(10);
            // A connection that dies this quickly after a "successful"
            // connect never really worked. The classic shape is the ssh hop
            // coming up while the remote mux server is gone (the host
            // rebooted): the proxy spawns fine and then exits on its first
            // read, so connect() reports success and the session dies within
            // a second.
            const SHORT_SESSION: Duration = Duration::from_secs(15);
            // After this much continuous failure, stop hammering the
            // network and park until the user asks for another round (the
            // sidebar Reconnect button). Nothing is torn down: the domain
            // stays attached and every window and pane survives, ready for
            // the next attempt.
            const GIVE_UP_AFTER: Duration = Duration::from_secs(120);

            let mut backoff = BASE_INTERVAL;
            // When the outage in progress began, or None while the session
            // is healthy. It is kept across rounds: a transport that comes
            // back every time only for the restored session to be refused
            // is as much an outage as a network that stays down, and a
            // clock restarted on every round could never reach the give-up.
            let mut outage_started: Option<std::time::Instant> = None;
            // Consecutive sessions that died within SHORT_SESSION of
            // connecting. Only established-then-dead sessions count; a
            // connect() that fails outright (network still down) does not.
            let mut short_sessions = 0usize;
            // One reconnect UI for the lifetime of this client, reused across
            // reconnect cycles. It is closed by a successful reattach or when
            // we give up; creating one per cycle piles up dead relays while
            // the remote is unhealthy. It starts with no window at all and
            // grows one only if a prompt needs answering, so window placement
            // and Space drift are the relay's problem, not ours.
            let mut reconnect_ui: Option<ConnectionUI> = None;

            let mut pending_reattach_ui: Option<ConnectionUI> = None;
            'client: loop {
                if shutdown_rx.is_closed() {
                    break;
                }
                let session_started = std::time::Instant::now();
                let generation = NEXT_CONNECTION_GENERATION.fetch_add(1, Ordering::AcqRel);
                reader_connection_generation.store(generation, Ordering::Release);
                let (abort_tx, abort_rx) = bounded(1);
                *reader_abort.lock().unwrap() = Some((generation, abort_tx.clone()));
                // Capture this generation before the reattach task can take
                // the proxy result. A Windows proxy cannot restart the server.
                let restoring_proxy = if pending_reattach_ui.is_some()
                    && !reconnectable.host_shell.starts_servers()
                {
                    reconnectable.proxy_end.lock().unwrap().clone()
                } else {
                    None
                };
                if let (Some(reattach_ui), Some(local_domain_id)) =
                    (pending_reattach_ui.take(), local_domain_id)
                {
                    let phase = Arc::clone(&reader_connection_phase);
                    let current_generation = Arc::clone(&reader_connection_generation);
                    let original_client_id = reader_client_id.clone();
                    promise::spawn::spawn_into_main_thread(async move {
                        match ClientDomain::reattach(
                            local_domain_id,
                            generation,
                            reattach_ui.clone(),
                        )
                        .or(async {
                            smol::Timer::after(REGISTRATION_TIMEOUT).await;
                            bail!("mux session restoration did not complete within {REGISTRATION_TIMEOUT:?}")
                        })
                        .await
                        {
                            Ok(mark_ready) => {
                                if current_generation.load(Ordering::Acquire) != generation { return; }
                                if mark_ready {
                                    phase.compare_exchange(
                                        ClientConnectionPhase::Syncing as u8,
                                        ClientConnectionPhase::Ready as u8,
                                        Ordering::AcqRel, Ordering::Acquire,
                                    ).ok();
                                    log::info!("Reconnected and restored generation {generation}");
                                } else {
                                    log::info!(
                                        "Replacement mux topology restored for generation \
                                         {generation}; waiting for frontend geometry"
                                    );
                                }
                                reattach_ui.close();
                                crate::domain::wake_thinkterm_frontend();
                            }
                            Err(err) => {
                                log::error!("reattach failed for generation {generation}: {}", thinkterm_quic::diagnostics::failure_kind(&err));
                                let retry = ClientDomain::get_client_inner_for_domain(local_domain_id)
                                    .is_ok_and(|inner| inner.client.client_id == original_client_id
                                        && inner.client.connection_generation() == generation);
                                // This sender addresses the failed reader itself. A missing or
                                // replaced domain must not prevent its cancellation.
                                let _ = abort_tx.try_send(GenerationAbort { reason: format!("{err:#}"), retry });
                                reattach_ui.close();
                            }
                        }
                    })
                    .detach();
                }
                let connection_result = client_thread(
                    &mut reconnectable,
                    local_domain_id,
                    generation,
                    &mut receiver,
                    &shutdown_rx,
                    &abort_rx,
                );
                reconnectable.connect_transport.lock().unwrap().take();
                // A connection over QUIC whose mux session never got going,
                // or ended as soon as it had, sends this host's next ones
                // to SSH for a while. One let go of, or handed to another
                // client, says nothing about QUIC.
                let ended_on_purpose = connection_result.as_ref().is_err_and(|e| {
                    e.root_cause()
                        .downcast_ref::<NotReconnectableError>()
                        .is_some()
                });
                use crate::quic_way::MuxSession;
                let was_ready = reader_connection_phase.load(Ordering::Acquire)
                    == ClientConnectionPhase::Ready as u8;
                let session_lasted = session_started.elapsed() >= SHORT_SESSION;
                reconnectable
                    .quic
                    .connection_ended(if was_ready && session_lasted {
                        MuxSession::Healthy {
                            started: session_started,
                        }
                    } else if ended_on_purpose {
                        MuxSession::Abandoned
                    } else {
                        MuxSession::Failed
                    });
                if let Err(e) = connection_result {
                    *reader_abort.lock().unwrap() = None;
                    // A client let go of on purpose ends so: nothing to warn
                    // of, however often a command asks and lets go.
                    let let_go = matches!(
                        e.root_cause().downcast_ref::<NotReconnectableError>(),
                        Some(NotReconnectableError::ClientWasDestroyed)
                    );
                    log::log!(
                        if let_go {
                            log::Level::Debug
                        } else {
                            log::Level::Warn
                        },
                        "mux connection generation {generation} ended in {:?}: {}",
                        ClientConnectionPhase::from_u8(
                            reader_connection_phase.load(Ordering::Acquire)
                        ),
                        if ended_on_purpose {
                            "closed locally"
                        } else {
                            thinkterm_quic::diagnostics::failure_kind(&e)
                        }
                    );
                    if !reconnectable.reconnectable()
                        || local_domain_id.is_none()
                        || !reader_attached.load(Ordering::Acquire)
                        || shutdown_rx.is_closed()
                    {
                        log::debug!("client thread ended");
                        break;
                    }

                    let local_domain_id = local_domain_id.expect("checked above");

                    if let Some(ioerr) = e.root_cause().downcast_ref::<std::io::Error>() {
                        if let std::io::ErrorKind::UnexpectedEof = ioerr.kind() {
                            if !reconnectable.reconnect_on_eof() {
                                // Don't reconnect for a simple EOF
                                log::error!("server closed connection");
                                break;
                            }
                        }
                    }

                    if e.root_cause().is::<NotReconnectableError>() {
                        log::debug!("client no longer attached; won't try to reconnect");
                        break;
                    }

                    // A fatal error reported by the reattach task (codec
                    // version mismatch). The transport itself reconnects
                    // fine, so retrying would cycle forever with the real
                    // error visible only to a headless UI; show it in a
                    // window of its own and stop.
                    if let Some(reason) = reader_fatal_connection_error.lock().unwrap().take() {
                        log::error!("fatal attach error; won't try to reconnect");
                        log::debug!("fatal attach error: {reason}");
                        let ui = ConnectionUI::new_with_no_close_delay();
                        ui.title("ThinkTerm: connection failed");
                        ui.output_str(&format!("{reason}\n"));
                        break;
                    }

                    reader_connection_phase
                        .store(ClientConnectionPhase::Reconnecting as u8, Ordering::Release);
                    crate::domain::wake_thinkterm_frontend();
                    // A Reconnect asked for while connected is not for this.
                    take_reconnect_request(&reader_retry_now, &resume_reconnect_rx);

                    if session_lasted {
                        // The previous connection genuinely worked; restart
                        // the retry schedule from scratch.
                        short_sessions = 0;
                        backoff = BASE_INTERVAL;
                    } else {
                        short_sessions += 1;
                        // A session that dies at once is retried with the
                        // same backoff as a transport that never comes up;
                        // otherwise a refused restore was retried every
                        // BASE_INTERVAL for as long as the process lived.
                        backoff = (backoff + backoff).min(MAX_INTERVAL);
                    }
                    // A session that was restored ends the outage, however
                    // briefly it lived: a flapping link keeps being retried,
                    // as it always was. One that never became usable keeps
                    // the clock running -- unless it stayed up longer than
                    // the whole give-up window, which no refused restore
                    // does; that is a connection that worked without ever
                    // being marked so, and its drop is a new outage, not the
                    // hours-old one parking us on the first try.
                    outage_started = outage_clock_after_session(
                        outage_started,
                        was_ready,
                        session_started.elapsed(),
                        GIVE_UP_AFTER,
                    );
                    let outage_started = outage_started.get_or_insert_with(std::time::Instant::now);
                    let mut stopped = restoring_proxy
                        .filter(|_| !was_ready)
                        .and_then(|end| block_on(end.why()));

                    // A successful reattach closes the UI behind our back;
                    // detect that so we build a fresh one when needed.
                    if reconnect_ui.as_ref().map_or(false, |ui| !ui.test_alive()) {
                        reconnect_ui = None;
                    }

                    loop {
                        if shutdown_rx.is_closed() {
                            break 'client;
                        }
                        // Reconnect silently. The outage is already on screen
                        // four ways — an opaque overlay across every pane of
                        // this domain, the orange sidebar Space icon, the
                        // sidebar Reconnect row once we suspend, and the Space
                        // menu group header — so a progress UI here was only
                        // ever a fifth copy, and one that stole the user's
                        // active tab or opened a window over a frozen session.
                        // The lazy UI grows a window only if ssh genuinely
                        // needs a password or a host key confirmed.
                        let mut ui = match &reconnect_ui {
                            Some(ui) => ui.clone(),
                            None => {
                                let ui = ConnectionUI::new_lazy(mux::connui::ConnectionUIParams {
                                    host_domain_id: Some(local_domain_id),
                                    ..Default::default()
                                });
                                ui.title("ThinkTerm: Reconnecting...");
                                reconnect_ui = Some(ui.clone());
                                ui
                            }
                        };

                        // Set when we should stop retrying and park, rather
                        // than keep going or tear the domain down.
                        let mut suspend: Option<String> = None;
                        let mut guidance = None;

                        // Judged before the attempt, on how long the domain
                        // has been unusable: the network staying down and a
                        // transport that reconnects only for the restore to
                        // fail both count.
                        if let Some(reason) = stopped.take() {
                            // Show the remedy even when reattach was headless.
                            // Park with the panes intact for a manual retry.
                            let notice = ConnectionUI::new_with_no_close_delay();
                            notice.title("ThinkTerm: connection failed");
                            notice.output_str(&format!("{reason}\n"));
                            guidance = Some(notice);
                            suspend = Some("the remote session server is stopped".to_string());
                        } else if outage_started.elapsed() >= GIVE_UP_AFTER {
                            if reconnectable.is_local_session_host() {
                                // The local session host keeps trying at the
                                // capped interval: its Space is a local one
                                // with no Reconnect row, so a parked retry
                                // could never be resumed. And a server that
                                // kept dying at once gets started again after
                                // this long; nothing else would ever try.
                                log::warn!(
                                    "the session server has been unreachable for \
                                     {GIVE_UP_AFTER:?}; starting it again if nothing answers"
                                );
                                short_sessions = 0;
                                *outage_started = std::time::Instant::now();
                            } else {
                                suspend =
                                    Some(format!("unable to reconnect for {GIVE_UP_AFTER:?}"));
                            }
                        }

                        if suspend.is_some() {
                            // Parked below; no further attempt this round.
                        } else if ui
                            .sleep_or_until(
                                &format!("client disconnected {}; will reconnect", e),
                                backoff,
                                Arc::clone(&reader_retry_now),
                            )
                            .is_err()
                        {
                            // Only reachable once a prompt window exists and
                            // the user dismissed it; the silent path always
                            // answers a sleep with Ok.
                            suspend = Some("reconnect prompt dismissed".to_string());
                        } else {
                            if shutdown_rx.is_closed() {
                                break 'client;
                            }
                            if take_reconnect_request(&reader_retry_now, &resume_reconnect_rx) {
                                // Asked for now, by Reconnect in the sidebar:
                                // a fresh round, as after a parked loop resumes.
                                log::info!("retrying now, as asked");
                                *outage_started = std::time::Instant::now();
                                backoff = BASE_INTERVAL;
                                short_sessions = 0;
                            }
                            let initial = false;
                            // Normally a reconnect must not auto-start a
                            // server: during a network blip the server is
                            // alive and would be fought by a second instance.
                            // But when freshly established sessions keep dying
                            // instantly, the ssh hop is fine and it is the
                            // remote mux server that is gone (e.g. the host
                            // rebooted); refusing auto-start then loops
                            // forever without ever converging. Let the proxy
                            // revive the server after a couple of instant
                            // deaths — it still only spawns one if connecting
                            // to the existing socket fails.
                            // The local session host is started again
                            // whenever nothing answers -- unless what was
                            // started keeps dying at once, which no restart
                            // fixes; then the backoff and the give-up apply.
                            let no_auto_start = if reconnectable.is_local_session_host() {
                                short_sessions >= 3
                            } else {
                                short_sessions < 2
                            };
                            match reconnectable.connect(initial, &mut ui, no_auto_start) {
                                Ok(_) => {
                                    log::info!("Transport reconnected; restoring mux session");
                                    reader_connection_phase.store(
                                        ClientConnectionPhase::Registering as u8,
                                        Ordering::Release,
                                    );
                                    pending_reattach_ui = Some(ui.clone());
                                    crate::domain::wake_thinkterm_frontend();
                                    break;
                                }
                                Err(err) => {
                                    backoff = (backoff + backoff).min(MAX_INTERVAL);
                                    if err.is::<wezterm_ssh::HostVerificationFailed>()
                                        || err.is::<wezterm_ssh::HostIdentityUnavailable>()
                                    {
                                        suspend = Some("the SSH host key changed".to_string());
                                    } else if is_auth_cancelled(&err) {
                                        // We asked and they declined; another
                                        // attempt would only ask again.
                                        suspend = Some("authentication was declined".to_string());
                                    } else if is_stored_password_refused(&err) {
                                        // Sending it again changes nothing
                                        // but the server's count of failed
                                        // sign-ins from this address.
                                        suspend =
                                            Some("the stored password was refused".to_string());
                                    } else {
                                        ui.output_str(&format!(
                                            "problem reconnecting: {}; will reconnect in {:?}\n",
                                            err, backoff
                                        ));
                                    }
                                }
                            }
                        }

                        if let Some(reason) = suspend {
                            log::error!("{reason}; suspending retries until requested");
                            if let Some(ui) = reconnect_ui.take() {
                                ui.close();
                            }
                            reader_connection_phase
                                .store(ClientConnectionPhase::Suspended as u8, Ordering::Release);
                            crate::domain::wake_thinkterm_frontend();
                            let resume = block_on(smol::future::or(
                                async {
                                    let _ = shutdown_rx.recv().await;
                                    Err(())
                                },
                                async { resume_reconnect_rx.recv().await.map_err(|_| ()) },
                            ));
                            // Keep the diagnostic visible until dismissed,
                            // reconnected manually, or the domain is closed.
                            if let Some(notice) = guidance {
                                notice.close();
                            }
                            match resume {
                                Ok(()) => {
                                    // The Reconnect that woke it is answered.
                                    reader_retry_now.store(false, Ordering::Release);
                                    reader_connection_phase.store(
                                        ClientConnectionPhase::Reconnecting as u8,
                                        Ordering::Release,
                                    );
                                    crate::domain::wake_thinkterm_frontend();
                                    *outage_started = std::time::Instant::now();
                                    backoff = BASE_INTERVAL;
                                    short_sessions = 0;
                                }
                                Err(_) => {
                                    // Every Client handle is gone; nobody can
                                    // ever resume us.
                                    log::error!(
                                        "reconnect suspended and client dropped; detaching"
                                    );
                                    break 'client;
                                }
                            }
                        }
                    }
                } else {
                    log::error!("client_thread returned without any error condition");
                    break;
                }
            }

            // Whatever ended the loop (not reconnectable, or every Client
            // handle gone), don't leave the reconnect UI behind. The domain
            // detaches below, so we are no longer "reconnecting".
            close_reader_queue(&receiver);
            *reader_abort.lock().unwrap() = None;
            reader_connection_phase.store(ClientConnectionPhase::Detached as u8, Ordering::Release);
            crate::domain::wake_thinkterm_frontend();
            if let Some(ui) = reconnect_ui.take() {
                ui.close();
            }

            async fn detach(local_domain_id: DomainId, client_id: ClientId) -> anyhow::Result<()> {
                if let Some(mux) = Mux::try_get() {
                    let client_domain = mux
                        .get_domain(local_domain_id)
                        .ok_or_else(|| anyhow!("no such domain {}", local_domain_id))?;
                    let client_domain =
                        client_domain
                            .downcast_ref::<ClientDomain>()
                            .ok_or_else(|| {
                                anyhow!("domain {} is not a ClientDomain instance", local_domain_id)
                            })?;
                    // A client that was replaced while it was still alive --
                    // the attach path does that after updating a remote
                    // server -- must not tear down the domain its successor
                    // now owns.
                    let owned = client_domain
                        .inner()
                        .map(|inner| inner.client.client_id == client_id)
                        .unwrap_or(false);
                    if owned {
                        client_domain.perform_detach();
                    } else {
                        log::info!(
                            "domain {} is now attached through another client; \
                             the superseded client leaves it alone",
                            local_domain_id
                        );
                    }
                }
                Ok(())
            }
            if let Some(domain_id) = local_domain_id {
                let client_id = reader_client_id;
                promise::spawn::spawn_into_main_thread(async move {
                    detach(domain_id, client_id).await.ok();
                })
                .detach();
            }
        });

        Self {
            sender,
            shutdown,
            abort,
            attached,
            local_domain_id,
            is_reconnectable,
            is_local,
            client_id,
            client_domain_config,
            connection_phase,
            resume_reconnect_tx,
            retry_now,
            remote_server_id,
            remote_os_release,
            connection_generation,
            fatal_connection_error,
            connect_transport,
            proxy_end,
            plugin_way,
            stored_passwords,
            quic_setting,
        }
    }

    /// How a connection for plugin frames alone is opened to the server
    /// this client is connected to (`plugin_link::PluginLink::open`); none
    /// while it is not connected, or where no second way is known.
    pub fn plugin_way(&self) -> Option<crate::plugin_link::PluginWay> {
        if self.connection_phase() != ClientConnectionPhase::Ready {
            return None;
        }
        self.plugin_way.lock().ok()?.clone()
    }

    pub fn verified_connect_session(&self) -> Option<VerifiedConnectSession> {
        if self.connection_phase() != ClientConnectionPhase::Ready || self.local_domain_id.is_none()
        {
            return None;
        }
        let transport = self.connect_transport.lock().ok()?;
        let transport = transport.as_ref()?;
        Some(VerifiedConnectSession {
            session: Arc::clone(&transport.session),
            live: Arc::downgrade(&transport.live),
            command: transport.command.clone(),
            source: transport.source.clone(),
            suspect: transport.suspect.clone(),
        })
    }

    /// Mark the connection as failed in a way no amount of retrying can fix.
    /// The reconnect loop surfaces the reason and stops after the current
    /// session dies.
    pub fn set_fatal_connection_error(&self, reason: String) {
        self.fatal_connection_error.lock().unwrap().replace(reason);
    }

    /// See `ClientDomainConfig::is_local_session_host`.
    pub fn is_local_session_host(&self) -> bool {
        self.client_domain_config.is_local_session_host()
    }

    pub fn into_client_domain_config(self) -> ClientDomainConfig {
        self.client_domain_config
    }

    /// The socket this client reached, when it reached a unix domain's socket
    /// on this machine: the one it is connected to, after any fallback
    /// `new_default_unix_domain` made. `None` through a proxy command, whose
    /// socket is the other end's.
    pub fn unix_socket_path(&self) -> Option<std::path::PathBuf> {
        match &self.client_domain_config {
            ClientDomainConfig::Unix(domain) if domain.proxy_command.is_none() => {
                Some(domain.socket_path())
            }
            _ => None,
        }
    }

    pub async fn verify_version_compat(
        &self,
        ui: &ConnectionUI,
    ) -> anyhow::Result<GetCodecVersionResponse> {
        match self
            .send_bootstrap_pdu(Pdu::GetCodecVersion(GetCodecVersion {}))
            .or(async {
                smol::Timer::after(Duration::from_secs(60)).await;
                Err(Timeout).context("Timeout")
            })
            .await
        {
            Ok(Pdu::GetCodecVersionResponse(info)) if info.codec_vers == CODEC_VERSION => {
                log::trace!(
                    "Server version is {} (codec version {})",
                    info.version_string,
                    info.codec_vers
                );
                // A domain whose socket leads back to this very process. A
                // config shared between a mux server and its clients lists
                // the unix domain the server serves, and the server holds a
                // client domain for it too. Attaching it would mirror every
                // window this mux has as a new window in the same mux, which
                // the mirror then mirrors again, without end.
                let own_id = mux::Mux::try_get().map(|mux| mux.runtime_server_id().to_string());
                if leads_back_to_this_process(own_id.as_deref(), &info.server_id) {
                    anyhow::bail!(
                        "refusing to attach: this connection leads back to this very process \
                         (server id {})",
                        info.server_id
                    );
                }
                if let Some(mismatch) =
                    describe_server_build_mismatch(config::wezterm_version(), &info.version_string)
                {
                    log::warn!("{mismatch}");
                }
                match self
                    .send_bootstrap_pdu(Pdu::SetClientId(SetClientId {
                        client_id: self.client_id.clone(),
                        is_proxy: false,
                    }))
                    .or(async {
                        // Without this, a server that answers the version
                        // query and then wedges leaves the attach hanging
                        // forever.
                        smol::Timer::after(Duration::from_secs(60)).await;
                        Err(anyhow::Error::new(VersionHandshakeStalled {
                            timeout_secs: 60,
                        }))
                        .context("timed out waiting for SetClientId acknowledgement")
                    })
                    .await?
                {
                    Pdu::UnitResponse(_) => {}
                    Pdu::ErrorResponse(err) => anyhow::bail!(err.reason),
                    response => anyhow::bail!(
                        "unexpected SetClientId response during bootstrap: {response:?}"
                    ),
                }
                *self.remote_server_id.write().unwrap() = Some(info.server_id.clone());
                // Best effort, and its own request: see GetServerOsRelease for
                // why this cannot ride the version response. A server that
                // does not answer simply leaves the distro unknown.
                if let Ok(Pdu::GetServerOsReleaseResponse(os)) = self
                    .send_bootstrap_pdu(Pdu::GetServerOsRelease(GetServerOsRelease {}))
                    .or(async {
                        smol::Timer::after(Duration::from_secs(10)).await;
                        Err(Timeout).context("Timeout")
                    })
                    .await
                {
                    *self.remote_os_release.write().unwrap() = os.os_release_id;
                }
                self.mark_registration_complete()?;
                Ok(info)
            }
            Ok(Pdu::GetCodecVersionResponse(info)) => {
                let err = IncompatibleVersionError {
                    version: info.version_string,
                    codec_vers: info.codec_vers,
                };
                if !self.attached.load(Ordering::Acquire) {
                    self.close();
                }
                ui.output_str(&err.to_string());
                log::error!("{:?}", err);
                Err(err.into())
            }
            Ok(Pdu::ErrorResponse(err)) => anyhow::bail!(err.reason),
            Ok(response) => {
                anyhow::bail!("unexpected GetCodecVersion response during bootstrap: {response:?}")
            }
            Err(err) => {
                log::trace!("{:?}", err);
                // A timeout stays typed so the reattach path can classify
                // it as transient (retryable) rather than treating it like
                // an incompatibility.
                if err.root_cause().is::<Timeout>() {
                    let stalled = VersionHandshakeStalled { timeout_secs: 60 };
                    let msg = stalled.to_string();
                    ui.output_str(&msg);
                    log::error!("{msg}");
                    return Err(anyhow::Error::new(stalled));
                }
                let ended = self.proxy_end.lock().unwrap().take();
                if let Some(not_running) = match ended {
                    Some(ended) => ended.why().await,
                    None => None,
                } {
                    ui.output_str(&format!("{not_running}\n"));
                    return Err(not_running.into());
                }
                let msg = describe_handshake_failure(&err);
                ui.output_str(&msg);
                Err(BootstrapTransportError(anyhow!(msg)).into())
            }
        }
    }

    #[allow(dead_code)]
    pub fn local_domain_id(&self) -> Option<DomainId> {
        self.local_domain_id
    }

    pub fn resolve_default_unix_domain(
        prefer_mux: bool,
        class_name: &str,
    ) -> anyhow::Result<(config::UnixDomain, ResolvedVia)> {
        match std::env::var_os("WEZTERM_UNIX_SOCKET") {
            Some(path) if !path.is_empty() => Ok((
                config::UnixDomain {
                    socket_path: Some(path.into()),
                    ..Default::default()
                },
                ResolvedVia::Env,
            )),
            Some(_) | None => {
                if !prefer_mux {
                    if let Ok(gui) = crate::discovery::resolve_gui_sock_path(class_name) {
                        return Ok((
                            config::UnixDomain {
                                socket_path: Some(gui),
                                no_serve_automatically: true,
                                ..Default::default()
                            },
                            ResolvedVia::GuiSock,
                        ));
                    }
                }

                let config = configuration();
                Ok((
                    config
                        .unix_domains
                        .first()
                        .ok_or_else(|| {
                            anyhow!(
                                "no default unix domain is configured and WEZTERM_UNIX_SOCKET \
                                 is not set in the environment"
                            )
                        })?
                        .clone(),
                    ResolvedVia::ConfiguredDomain,
                ))
            }
        }
    }

    pub fn new_default_unix_domain(
        initial: bool,
        ui: &mut ConnectionUI,
        no_auto_start: bool,
        prefer_mux: bool,
        class_name: &str,
    ) -> anyhow::Result<Self> {
        let (unix_dom, via) = Self::resolve_default_unix_domain(prefer_mux, class_name)?;
        let gui_err = match Self::new_unix_domain(None, &unix_dom, initial, ui, no_auto_start) {
            Ok(client) => return Ok(client),
            // An explicit WEZTERM_UNIX_SOCKET, or the domain the user
            // configured, is the answer whether or not it answers: only the
            // published GUI socket is a guess we are allowed to walk back.
            Err(err) if via != ResolvedVia::GuiSock => return Err(err),
            Err(err) => err,
        };

        log::warn!(
            "the published GUI socket {:?} did not answer: {gui_err:#}; \
             falling back to the configured mux server",
            unix_dom.socket_path
        );
        ui.output_str(
            "The published GUI socket did not answer; \
             trying the configured mux server.\n",
        );

        let (fallback, _) = Self::resolve_default_unix_domain(true, class_name)?;
        Self::new_unix_domain(None, &fallback, initial, ui, no_auto_start)
            .with_context(|| format!("after the published GUI socket failed ({gui_err:#})"))
    }

    pub fn new_unix_domain(
        local_domain_id: Option<DomainId>,
        unix_dom: &UnixDomain,
        initial: bool,
        ui: &mut ConnectionUI,
        no_auto_start: bool,
    ) -> anyhow::Result<Self> {
        let mut reconnectable = Reconnectable::new(
            ClientDomainConfig::Unix(unix_dom.clone()),
            None,
            StoredPasswords::default(),
        );
        reconnectable.connect(initial, ui, no_auto_start)?;
        Ok(Self::new(local_domain_id, reconnectable))
    }

    /// A client on a socket the caller has connected to `unix_dom`'s
    /// server, for one it does not reconnect to: a server it only asks
    /// things of, or watches until it is gone.
    pub fn new_unix_stream(unix_dom: &UnixDomain, stream: UnixStream) -> anyhow::Result<Self> {
        Self::new_unix_stream_with_limit(unix_dom, stream, None)
    }

    /// A socket owned by another account gets a limit before even the
    /// version handshake is read; ordinary mux connections keep theirs.
    pub fn new_unix_stream_bounded(
        unix_dom: &UnixDomain,
        stream: UnixStream,
        payload_limit: usize,
    ) -> anyhow::Result<Self> {
        Self::new_unix_stream_with_limit(unix_dom, stream, Some(payload_limit))
    }

    fn new_unix_stream_with_limit(
        unix_dom: &UnixDomain,
        stream: UnixStream,
        payload_limit: Option<usize>,
    ) -> anyhow::Result<Self> {
        stream.set_read_timeout(Some(unix_dom.read_timeout))?;
        stream.set_write_timeout(Some(unix_dom.write_timeout))?;
        let stream: Box<dyn AsyncReadAndWrite> = Box::new(Async::new(stream)?);
        let mut reconnectable = Reconnectable::new(
            ClientDomainConfig::Unix(unix_dom.clone()),
            Some(stream),
            StoredPasswords::default(),
        );
        reconnectable.incoming_payload_limit = payload_limit;
        Ok(Self::new(None, reconnectable))
    }

    pub fn new_tls(
        local_domain_id: DomainId,
        tls_client: &TlsDomainClient,
        ui: &mut ConnectionUI,
    ) -> anyhow::Result<Self> {
        let mut reconnectable = Reconnectable::new(
            ClientDomainConfig::Tls(tls_client.clone()),
            None,
            StoredPasswords::default(),
        );
        let no_auto_start = true;
        reconnectable.connect(true, ui, no_auto_start)?;
        Ok(Self::new(Some(local_domain_id), reconnectable))
    }

    pub fn new_ssh(
        local_domain_id: DomainId,
        ssh_dom: &SshDomain,
        ui: &mut ConnectionUI,
    ) -> anyhow::Result<Self> {
        Self::new_ssh_with_passwords(local_domain_id, ssh_dom, StoredPasswords::of(ssh_dom), ui)
            .map(|(client, _)| client)
    }

    pub(crate) fn new_ssh_with_passwords(
        local_domain_id: DomainId,
        ssh_dom: &SshDomain,
        passwords: StoredPasswords,
        ui: &mut ConnectionUI,
    ) -> anyhow::Result<(Self, Option<SshFallback>)> {
        let mut reconnectable =
            Reconnectable::new(ClientDomainConfig::Ssh(ssh_dom.clone()), None, passwords);
        let fallback = reconnectable.ssh_connect(ssh_dom, true, ui, true, ssh_dom.quic)?;
        Ok((Self::new(Some(local_domain_id), reconnectable), fallback))
    }

    pub async fn send_pdu(&self, pdu: Pdu) -> anyhow::Result<Pdu> {
        // The first ListPanes follows registration, so it must stay on
        // the ordinary queue. Tag only a missing reply, before rpc! turns
        // a refusal or a wrong response into an application error.
        let initial_panes =
            matches!(&pdu, Pdu::ListPanes(_)) && !self.attached.load(Ordering::Acquire);
        let reply = self.send_pdu_with_registration_requirement(pdu, true).await;
        if initial_panes {
            reply.map_err(|err| BootstrapTransportError(err).into())
        } else {
            reply
        }
    }

    async fn send_bootstrap_pdu(&self, pdu: Pdu) -> anyhow::Result<Pdu> {
        self.send_pdu_with_registration_requirement(pdu, false)
            .await
            .map_err(|err| BootstrapTransportError(err).into())
    }

    /// Put `pdu` on the wire now, behind everything sent before it, and
    /// hand back its answer to await later. `send_pdu` waits for the answer
    /// in place; a caller that has to keep several requests in order cannot
    /// wait for each answer before sending the next, so this splits the two:
    /// the send is done when this returns.
    pub fn send_pdu_pipelined(
        &self,
        pdu: Pdu,
    ) -> impl std::future::Future<Output = anyhow::Result<Pdu>> + Send + 'static {
        log::trace!("send_pdu_pipelined {}", pdu.pdu_name());
        let (promise, rx) = bounded(1);
        // The channel is unbounded: try_send fails only once the reader is
        // gone, which is the same failure `send_pdu` reports.
        let sent = self
            .sender
            .try_send(ReaderMessage::SendPdu {
                pdu,
                promise,
                registration_required: true,
            })
            .map_err(|_| ChannelSendError)
            .context("send_pdu send");
        async move {
            sent?;
            rx.recv().await.context("send_pdu recv")?
        }
    }

    async fn send_pdu_with_registration_requirement(
        &self,
        pdu: Pdu,
        registration_required: bool,
    ) -> anyhow::Result<Pdu> {
        log::trace!("send_pdu {}", pdu.pdu_name());
        let (promise, rx) = bounded(1);
        self.sender
            .send(ReaderMessage::SendPdu {
                pdu,
                promise,
                registration_required,
            })
            .await
            .map_err(|_| ChannelSendError)
            .context("send_pdu send")?;
        rx.recv().await.context("send_pdu recv")?
    }

    pub async fn resolve_pane_id(&self, pane_id: Option<PaneId>) -> anyhow::Result<PaneId> {
        let pane_id: PaneId = match pane_id {
            Some(p) => p,
            None => {
                if let Ok(pane) = std::env::var("WEZTERM_PANE") {
                    pane.parse()?
                } else {
                    let mut clients = self.list_clients().await?.clients;
                    clients.retain(|client| client.focused_pane_id.is_some());
                    clients.sort_by(|a, b| b.last_input.cmp(&a.last_input));
                    if clients.is_empty() {
                        anyhow::bail!(
                            "--pane-id was not specified and $WEZTERM_PANE
                         is not set in the environment, and I couldn't
                         determine which pane was currently focused"
                        );
                    }

                    clients[0]
                        .focused_pane_id
                        .expect("to have filtered out above")
                }
            }
        };
        Ok(pane_id)
    }

    rpc!(ping, Ping = (), Pong);
    rpc!(list_panes, ListPanes = (), ListPanesResponse);
    rpc!(
        get_agent_statuses,
        GetAgentStatuses = (),
        GetAgentStatusesResponse
    );
    rpc!(
        get_foreground_programs,
        GetForegroundPrograms = (),
        GetForegroundProgramsResponse
    );
    rpc!(spawn_v2, SpawnV2, SpawnResponse);
    rpc!(split_pane, SplitPane, SpawnResponse);
    rpc!(spawn_pane_in_stack, SpawnPaneInStack, SpawnResponse);
    rpc!(
        spawn_background_pane_in_stack,
        SpawnBackgroundPaneInStack,
        SpawnResponse
    );
    rpc!(spawn_page, SpawnPage, SpawnPageResponse);
    rpc!(open_from_start, OpenFromStart, UnitResponse);
    rpc!(change_page, ChangePage, UnitResponse);
    rpc!(activate_pane_in_stack, ActivatePaneInStack, UnitResponse);
    rpc!(move_pane_to_stack, MovePaneToStack, UnitResponse);
    rpc!(swap_panes, SwapPanes, UnitResponse);
    rpc!(
        move_pane_to_new_tab,
        MovePaneToNewTab,
        MovePaneToNewTabResponse
    );
    rpc!(
        get_thinkterm_tree,
        GetThinkTermTree = (),
        ThinkTermTreeState
    );
    rpc!(
        mutate_thinkterm_tree,
        MutateThinkTermTree,
        ThinkTermTreeState
    );
    rpc!(
        get_import_session_status,
        GetImportSessionStatus,
        GetImportSessionStatusResponse
    );
    rpc!(import_session, ImportSessionRequest, ImportSessionResponse);
    rpc!(
        list_import_sessions,
        ListImportSessions,
        ListImportSessionsResponse
    );
    rpc!(
        preview_import_session,
        PreviewImportSession,
        PreviewImportSessionResponse
    );
    rpc!(
        get_thinkterm_session_state,
        GetThinkTermSessionState = (),
        ThinkTermSessionState
    );
    rpc!(
        ensure_thinkterm_thread,
        EnsureThinkTermThread,
        EnsureThinkTermThreadResponse
    );
    rpc!(set_client_viewport, SetClientViewport, ClientViewportState);
    rpc!(set_client_view, SetClientView, UnitResponse);
    rpc!(
        claim_client_viewport,
        ClaimClientViewport,
        ClientViewportState
    );
    rpc!(
        set_frontend_access_mode,
        SetFrontendAccessMode,
        FrontendAccessState
    );
    rpc!(write_to_pane, WriteToPane, UnitResponse);
    rpc!(send_paste, SendPaste, UnitResponse);
    rpc!(key_down, SendKeyDown, UnitResponse);
    rpc!(mark_program_status_seen, MarkProgramStatusSeen, UnitResponse);
    rpc!(mouse_event, SendMouseEvent, UnitResponse);
    rpc!(resize, Resize, UnitResponse);
    rpc!(set_zoomed, SetPaneZoomed, UnitResponse);
    rpc!(move_tab, MoveTab, UnitResponse);
    rpc!(activate_pane_direction, ActivatePaneDirection, UnitResponse);
    rpc!(
        get_pane_render_changes,
        GetPaneRenderChanges,
        LivenessResponse
    );
    rpc!(get_lines, GetLines, GetLinesResponse);
    rpc!(
        get_dimensions,
        GetPaneRenderableDimensions,
        GetPaneRenderableDimensionsResponse
    );
    rpc!(get_codec_version, GetCodecVersion, GetCodecVersionResponse);
    rpc!(
        get_connect_endpoint,
        GetConnectEndpoint,
        GetConnectEndpointResponse
    );
    rpc!(get_tls_creds, GetTlsCreds = (), GetTlsCredsResponse);
    rpc!(get_quic_creds, GetQuicCreds, GetQuicCredsResponse);
    rpc!(web_token_mint, WebTokenMint, WebTokenMintResponse);
    rpc!(web_token_list, WebTokenList = (), WebTokenListResponse);
    rpc!(web_token_revoke, WebTokenRevoke, WebTokenRevokeResponse);
    rpc!(share_start, ShareStart, ShareListResponse);
    rpc!(share_list, ShareList = (), ShareListResponse);
    rpc!(share_stop, ShareStop, UnitResponse);
    rpc!(share_kick, ShareKick, UnitResponse);
    rpc!(share_grant, ShareGrant, UnitResponse);
    rpc!(share_revoke, ShareRevoke, UnitResponse);
    rpc!(share_deny, ShareDeny, UnitResponse);
    rpc!(
        share_candidates,
        ShareCandidates = (),
        ShareCandidatesResponse
    );
    rpc!(share_incoming, ShareIncoming = (), ShareIncomingResponse);
    rpc!(share_discover, ShareDiscover = (), ShareDiscoverResponse);
    rpc!(share_join, ShareJoin, ShareJoinResponse);
    rpc!(share_request_control, ShareRequestControl, UnitResponse);
    rpc!(share_release_control, ShareReleaseControl, UnitResponse);
    rpc!(
        get_web_server_status,
        GetWebServerStatus = (),
        WebServerStatus
    );
    rpc!(set_web_server, SetWebServer, WebServerStatus);
    rpc!(
        search_scrollback,
        SearchScrollbackRequest,
        SearchScrollbackResponse
    );
    rpc!(kill_pane, KillPane, UnitResponse);
    rpc!(set_client_id, SetClientId, UnitResponse);
    rpc!(list_clients, GetClientList = (), GetClientListResponse);
    rpc!(set_window_workspace, SetWindowWorkspace, UnitResponse);
    rpc!(set_focused_pane_id, SetFocusedPane, UnitResponse);
    rpc!(get_image_cell, GetImageCell, GetImageCellResponse);
    rpc!(set_configured_palette_for_pane, SetPalette, UnitResponse);
    rpc!(set_tab_title, TabTitleChanged, UnitResponse);
    rpc!(set_pane_label, PaneLabelChanged, UnitResponse);
    rpc!(
        get_workspace_names,
        GetWorkspaceNames = (),
        GetWorkspaceNamesResponse
    );
    rpc!(set_window_title, WindowTitleChanged, UnitResponse);
    rpc!(rename_workspace, RenameWorkspace, UnitResponse);
    rpc!(erase_scrollback, EraseScrollbackRequest, UnitResponse);
    rpc!(
        get_pane_direction,
        GetPaneDirection,
        GetPaneDirectionResponse
    );
    rpc!(adjust_pane_size, AdjustPaneSize, UnitResponse);
    rpc!(get_pane_run_state, GetPaneRunState, GetPaneRunStateResponse);
    rpc!(subscribe_events, SubscribeEvents, UnitResponse);
}

// The flag only interrupts the sleep; the queued token owns the request.
// Clear the hint first so a concurrently queued request can wake the next
// wait. An answered request must not later wake a suspended retry loop.
fn take_reconnect_request(retry_now: &AtomicBool, resume: &Receiver<()>) -> bool {
    retry_now.store(false, Ordering::Release);
    resume.try_recv().is_ok()
}

/// The outage clock to carry into the next reconnect round, given how the
/// session that just ended fared. `None` means no outage is in progress.
fn outage_clock_after_session(
    prior: Option<std::time::Instant>,
    was_ready: bool,
    session_length: Duration,
    give_up_after: Duration,
) -> Option<std::time::Instant> {
    if was_ready || session_length >= give_up_after {
        None
    } else {
        prior
    }
}

#[cfg(test)]
mod tests {
    use super::{
        is_auth_cancelled, is_stored_password_refused, outage_clock_after_session, split_host_port,
        HostShell, ProxyStart, Reconnectable, StoredPasswords,
    };
    use crate::domain::ClientDomainConfig;
    use std::time::{Duration, Instant};

    #[test]
    fn a_remote_spawn_provides_a_search_path_only_as_a_fallback() {
        use codec::{Pdu, SplitPane};
        use mux::command_spec::{CommandSpec, CommandSpecExt, EnvVar};
        use portable_pty::CommandBuilder;

        let sent = |spec: CommandSpec, windows| {
            let mut request = Pdu::SplitPane(SplitPane {
                pane_id: 1,
                split_request: Default::default(),
                domain: thinkterm_proto::SpawnTabDomain::CurrentPaneDomain,
                command: Some(spec),
                command_dir: None,
                move_pane_id: None,
            });
            super::supply_legacy_path(&mut request, windows);
            let Pdu::SplitPane(split) = request else { unreachable!() };
            split.command.unwrap()
        };
        let mut cmd = CommandBuilder::new("tool");
        cmd.base_env("PATH", "private-path");
        cmd.base_env("THINKTERM_TEST_SENDER_ONLY", "private");
        let remote = CommandSpec::with_host_env(&cmd);
        for windows in [false, true] {
            let spec = sent(remote.clone(), windows);
            assert_eq!(spec.env.len(), 2);
            assert_eq!(spec.env[0], EnvVar::HOST_BASE);
            let path = &spec.env[1];
            assert!(path.is_from_base_env && path.key == b"PATH");
            let dirs = std::str::from_utf8(&path.value).unwrap();
            assert!(if windows {
                dirs.split(';').all(|d| d.starts_with(r"C:\Windows"))
            } else {
                dirs.split(':').all(|d| d.starts_with('/'))
            });
            // A current host uses its own PATH even with a fallback on the wire.
            let child = spec.into_command_builder();
            assert!(child.get_env("PATH") == CommandBuilder::new("tool").get_env("PATH"));
        }
        for (windows, key, value) in [(false, "PATH", ""), (true, "Path", r"D:\tools")] {
            let mut chosen = cmd.clone();
            chosen.env(key, value);
            let spec = CommandSpec::with_host_env(&chosen);
            assert!(sent(spec.clone(), windows) == spec);
        }
        cmd.env_clear();
        let empty = CommandSpec::with_host_env(&cmd);
        assert!(sent(empty, false).env.is_empty());
    }

    #[test]
    fn a_reverse_channel_timeout_interrupts_the_ssh_worker_kept_beside_quic() {
        use super::{AtomicBool, VerifiedConnectSession};
        use std::sync::Arc;

        // The worker is blocked in SSH I/O and cannot drain its requests.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (session, events) = wezterm_ssh::Session::connect(wezterm_ssh::ConfigMap::from([
            ("hostname".into(), "127.0.0.1".into()),
            ("port".into(), port.to_string()),
            ("user".into(), "test".into()),
        ]))
        .unwrap();
        let (suspect, notified) = smol::channel::bounded(1);
        let live = Arc::new(AtomicBool::new(true));
        let kept = VerifiedConnectSession {
            session: Arc::new(session),
            live: Arc::downgrade(&live),
            command: "true".into(),
            source: "test".into(),
            suspect: Some(suspect),
        };
        smol::block_on(async {
            let err = kept.open_reverse_channel().await.err().unwrap();
            assert!(err.to_string().contains("timed out"));
            assert!(notified.try_recv().is_ok());
            // The channel closes only when the SSH thread has exited, even
            // though this test deliberately retains the Session handle.
            // On Windows a socket shut down does not wake a thread already
            // waiting on it: the worker ends with libssh's own 10 s connect
            // timeout, counted from the start, instead.
            let ends_within = if cfg!(windows) {
                Duration::from_secs(10)
            } else {
                Duration::from_secs(2)
            };
            smol::future::or(async { while events.recv().await.is_ok() {} }, async {
                smol::Timer::after(ends_within).await;
                kept.session.shutdown();
                panic!("the SSH worker is still blocked");
            })
            .await;
        });
    }

    #[test]
    fn ending_the_reader_releases_requests_queued_after_the_last_reply() {
        use super::{close_reader_queue, ChannelSendError, ReaderMessage};
        use smol::channel::{bounded, unbounded};

        let (sender, receiver) = unbounded();
        let (promise, reply) = bounded(1);
        sender
            .try_send(ReaderMessage::RegistrationComplete {
                connection_generation: 1,
            })
            .unwrap();
        sender
            .try_send(ReaderMessage::SendPdu {
                pdu: codec::Pdu::ListPanes(codec::ListPanes {}),
                promise,
                registration_required: true,
            })
            .unwrap();
        close_reader_queue(&receiver);
        drop(receiver);
        assert!(sender.is_closed());
        assert!(reply
            .try_recv()
            .unwrap()
            .unwrap_err()
            .is::<ChannelSendError>());
    }

    #[test]
    fn pushes_wait_for_their_pane_in_the_order_they_came() {
        use super::{Pdu, WaitingPushes};

        let push = |text: &str| {
            Pdu::SetClipboard(codec::SetClipboard {
                pane_id: 7,
                clipboard: Some(text.into()),
                selection: wezterm_term::ClipboardSelection::Clipboard,
            })
        };
        let waiting = WaitingPushes::default();
        let first = waiting.join(1, 7, push("first"));
        let second = waiting.join(1, 7, push("second"));
        let _third = waiting.join(1, 7, push("third"));
        let _other_pane = waiting.join(1, 8, push("other pane"));
        let _reconnected = waiting.join(2, 7, push("reconnected"));

        // Its resync failed: it goes, and the others keep their places.
        drop(second);
        assert_eq!(waiting.next(1, 7), Some(push("first")));
        assert_eq!(waiting.next(1, 7), Some(push("third")));
        assert_eq!(waiting.next(1, 7), None);
        assert_eq!(waiting.next(1, 8), Some(push("other pane")));
        assert_eq!(waiting.next(2, 7), Some(push("reconnected")));

        // Applied by another while it waited, it takes nothing along.
        let _later = waiting.join(1, 7, push("later"));
        drop(first);
        assert_eq!(waiting.next(1, 7), Some(push("later")));
        assert!(waiting.line.lock().unwrap().is_empty());
    }

    #[test]
    fn immediate_reconnect_consumes_the_request_before_a_later_suspension() {
        use super::{take_reconnect_request, AtomicBool, Ordering};
        let (sender, receiver) = smol::channel::bounded(1);
        let hint = AtomicBool::new(false);
        sender.try_send(()).unwrap();
        hint.store(true, Ordering::Release);
        assert!(take_reconnect_request(&hint, &receiver));
        assert!(!hint.load(Ordering::Acquire));
        // Neither give-up nor a declined prompt may wake on the old click.
        assert!(matches!(
            receiver.try_recv(),
            Err(smol::channel::TryRecvError::Empty)
        ));
        assert!(!take_reconnect_request(&hint, &receiver));
        // A new click still wakes a parked loop.
        sender.try_send(()).unwrap();
        hint.store(true, Ordering::Release);
        assert!(receiver.try_recv().is_ok());
    }

    #[test]
    fn reconnect_tokens_are_authoritative_even_when_the_hint_arrives_late() {
        use super::{take_reconnect_request, AtomicBool, Ordering};
        let (sender, receiver) = smol::channel::bounded(1);
        let hint = AtomicBool::new(false);
        // The reader can run between publication of the token and hint.
        sender.try_send(()).unwrap();
        assert!(take_reconnect_request(&hint, &receiver));
        hint.store(true, Ordering::Release);
        assert!(!take_reconnect_request(&hint, &receiver));
        assert!(!hint.load(Ordering::Acquire));
        sender.try_send(()).unwrap();
        assert!(take_reconnect_request(&hint, &receiver));
    }

    #[test]
    fn releasing_a_share_tap_drops_payloads_without_removing_its_replacement() {
        use super::{ShareUpdateTap, UnilateralSink};
        use codec::{Pdu, ShareStateChanged};

        for replaced in [false, true] {
            let (sender, receiver) = crate::share_queue::channel();
            sender
                .send(Pdu::ShareStateChanged(ShareStateChanged {
                    share_id: 1,
                    controlling: true,
                    requested: false,
                    controller: None,
                    ended: None,
                }))
                .unwrap();
            let (replacement, next) = crate::share_queue::channel();
            let mut installed = Some(UnilateralSink::Share(if replaced {
                replacement
            } else {
                sender
            }));
            let tap = ShareUpdateTap { receiver };
            tap.release(&mut installed);
            assert!(matches!(
                tap.try_recv(),
                Err(smol::channel::TryRecvError::Closed)
            ));
            if replaced {
                installed
                    .as_ref()
                    .unwrap()
                    .send(Pdu::ShareStateChanged(ShareStateChanged {
                        share_id: 1,
                        controlling: false,
                        requested: false,
                        controller: None,
                        ended: Some("stopped".into()),
                    }))
                    .unwrap();
                assert!(matches!(
                    next.try_recv(),
                    Ok(crate::share_queue::Update::Ended(reason)) if reason == "stopped"
                ));
            } else {
                assert!(installed.is_none());
            }
        }
    }

    #[test]
    fn a_tls_address_splits_into_host_and_port() {
        assert_eq!(split_host_port("server-a:8080"), Some(("server-a", 8080)));
        assert_eq!(split_host_port("[fd7a::2]:8080"), Some(("fd7a::2", 8080)));
        assert_eq!(split_host_port("server-a"), None);
        assert_eq!(split_host_port("server-a:port"), None);
    }

    #[test]
    fn a_restored_session_ends_the_outage() {
        let old = Some(Instant::now() - Duration::from_secs(3600));
        assert_eq!(
            outage_clock_after_session(old, true, Duration::from_secs(3), Duration::from_secs(120)),
            None
        );
    }

    #[test]
    fn a_short_refused_session_keeps_the_clock_running() {
        let old = Some(Instant::now() - Duration::from_secs(3600));
        assert_eq!(
            outage_clock_after_session(
                old,
                false,
                Duration::from_secs(3),
                Duration::from_secs(120)
            ),
            old
        );
    }

    #[test]
    fn a_long_session_that_was_never_marked_ready_still_ends_the_outage() {
        let old = Some(Instant::now() - Duration::from_secs(3600));
        assert_eq!(
            outage_clock_after_session(
                old,
                false,
                Duration::from_secs(600),
                Duration::from_secs(120)
            ),
            None
        );
    }

    #[test]
    fn a_password_given_later_is_the_one_the_next_sign_in_uses() {
        let dom = config::SshDomain {
            remote_address: "example.invalid:2222".to_string(),
            username: Some("me".to_string()),
            stored_password: Some("example-old".to_string()),
            jump_hosts: vec![config::SshJumpHost {
                remote_address: "jump.invalid:22".to_string(),
                username: Some("me".to_string()),
                stored_password: Some("jump-old".to_string()),
                ..Default::default()
            }],
            ..Default::default()
        };
        let reconnectable = Reconnectable::new(
            ClientDomainConfig::Ssh(dom.clone()),
            None,
            StoredPasswords::of(&dom),
        );
        let held = reconnectable.stored_passwords();
        assert_eq!(held, StoredPasswords::of(&dom));
        assert_eq!(held.host.as_deref(), Some("example-old"));
        assert_eq!(held.jumps[0].route, "me@jump.invalid:22");
        assert_eq!(held.jumps[0].password.as_deref(), Some("jump-old"));

        // What `Client::set_stored_passwords` does, from the other end.
        let mut newer = dom.clone();
        newer.stored_password = Some("example-new".to_string());
        newer.jump_hosts[0].stored_password = Some("jump-new".to_string());
        let new = StoredPasswords::of(&newer);
        assert!(reconnectable
            .stored_passwords
            .lock()
            .unwrap()
            .replace_if_same_way(new.clone()));
        assert_eq!(reconnectable.stored_passwords(), new);

        // Kept for another host, or for the same one reached another way,
        // they are not taken.
        let mut elsewhere = newer.clone();
        elsewhere.remote_address = "elsewhere.invalid:2222".to_string();
        let mut other_gateway = newer.clone();
        other_gateway.jump_hosts.clear();
        other_gateway
            .ssh_option
            .insert("proxyjump".to_string(), "me@gateway.invalid".to_string());
        for other in [elsewhere, other_gateway] {
            assert!(!reconnectable
                .stored_passwords
                .lock()
                .unwrap()
                .replace_if_same_way(StoredPasswords::of(&other)));
            assert_eq!(reconnectable.stored_passwords(), new);
        }

        let no_password = Reconnectable::new(
            ClientDomainConfig::Unix(config::UnixDomain::default()),
            None,
            StoredPasswords::default(),
        );
        assert_eq!(no_password.stored_passwords(), StoredPasswords::default());
    }

    #[test]
    fn only_the_local_session_host_reconnects_over_a_unix_socket() {
        let plain = Reconnectable::new(
            ClientDomainConfig::Unix(config::UnixDomain::default()),
            None,
            StoredPasswords::default(),
        );
        let mut plain = plain;
        assert!(!plain.reconnectable());
        assert!(!plain.reconnect_on_eof());
        assert!(!plain.is_local_session_host());

        let mut host = Reconnectable::new(
            ClientDomainConfig::Unix(config::UnixDomain {
                local_session_host: true,
                ..Default::default()
            }),
            None,
            StoredPasswords::default(),
        );
        assert!(host.reconnectable());
        assert!(host.reconnect_on_eof());
        assert!(host.is_local_session_host());
    }

    #[test]
    fn auth_cancellation_survives_being_wrapped_in_context() {
        // The reconnect loop parks instead of retrying when it sees this, so
        // it has to keep matching however far up the stack it is re-wrapped.
        let err = anyhow::Error::new(mux::ssh::AuthCancelledError)
            .context("ssh_connect_with_ui_and_password")
            .context("reconnecting");
        assert!(is_auth_cancelled(&err));
    }

    #[test]
    fn an_ordinary_failure_is_not_auth_cancellation() {
        let err = anyhow::anyhow!("Connecting to host within 10s: timed out");
        assert!(!is_auth_cancelled(&err));
    }

    #[test]
    fn a_refused_stored_password_survives_being_wrapped_in_context() {
        // The reconnect loop parks on this too, rather than send the same
        // password again.
        let err = anyhow::Error::new(mux::ssh::StoredPasswordRefused(
            "password auth status: Denied".to_string(),
        ))
        .context("ssh_connect_with_ui_and_password")
        .context("reconnecting");
        assert!(is_stored_password_refused(&err));
        assert!(!is_auth_cancelled(&err));
    }

    #[test]
    fn a_refusal_without_the_marker_is_an_ordinary_failure() {
        let err = anyhow::anyhow!("Error: password auth status: Denied");
        assert!(!is_stored_password_refused(&err));
    }

    #[test]
    fn remote_mux_command_uses_configured_path() {
        assert_eq!(
            Reconnectable::remote_mux_command(
                HostShell::Plain,
                &Some("/opt/bin/wezterm".to_string()),
                "cli tlscreds"
            ),
            "/opt/bin/wezterm cli tlscreds"
        );
    }

    #[test]
    fn only_a_deadline_is_an_ssh_response_timeout() {
        use std::io::{ErrorKind, Write};
        let (mut ours, mut theirs) = filedescriptor::socketpair().unwrap();
        theirs.write_all(b"too much").unwrap();
        let oversized = super::read_bytes_until_closed_by(
            &mut ours,
            Instant::now() + Duration::from_secs(2),
            3,
        );
        assert_eq!(oversized.unwrap_err().kind(), ErrorKind::InvalidData);
        let stalled = super::read_bytes_until_closed_by(&mut ours, Instant::now(), 3);
        assert_eq!(stalled.unwrap_err().kind(), ErrorKind::TimedOut);
    }

    /// The command asking for QUIC reaches the host's binary whole, key
    /// included, from a set path and from the one the default finds.
    #[cfg(unix)]
    #[test]
    fn the_quic_creds_command_reaches_the_binary_with_the_key() {
        use std::os::unix::fs::PermissionsExt;

        assert_eq!(
            Reconnectable::quic_creds_command(
                HostShell::Script,
                &Some("/opt/bin/thinkterm".to_string()),
                true,
                "ab"
            ),
            "/opt/bin/thinkterm cli --prefer-mux quic-creds --client-key ab"
        );
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let bin = home.join(".local/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let said = bin.join("thinkterm");
        std::fs::write(&said, "#!/bin/sh\necho \"$@\"\n").unwrap();
        std::fs::set_permissions(&said, std::fs::Permissions::from_mode(0o755)).unwrap();
        // A PATH with an `sh` and no ThinkTerm.
        std::os::unix::fs::symlink("/bin/sh", dir.path().join("sh")).unwrap();
        let started = "cli --prefer-mux quic-creds --client-key 0a1b";
        let existing = "cli --prefer-mux --no-auto-start quic-creds --client-key 0a1b";
        assert_eq!(
            Reconnectable::quic_creds_command(HostShell::Plain, &None, false, "0a1b"),
            format!("thinkterm {existing}")
        );
        for (shell, auto_start, args) in [
            (HostShell::Script, true, started),
            (HostShell::Script, false, existing),
            (HostShell::ThroughSh, true, started),
            (HostShell::ThroughSh, false, existing),
        ] {
            let command = Reconnectable::quic_creds_command(shell, &None, auto_start, "0a1b");
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(&command)
                .env_clear()
                .env("HOME", &home)
                .env("PATH", dir.path())
                .output()
                .unwrap();
            assert!(out.status.success(), "{}: {:?}", command, out);
            assert_eq!(
                String::from_utf8_lossy(&out.stdout).trim(),
                args,
                "{}",
                command
            );
        }
    }

    #[test]
    fn remote_mux_command_defaults_to_thinkterm_with_wezterm_fallback() {
        let cmd =
            Reconnectable::remote_mux_command(HostShell::Script, &None, "cli --prefer-mux proxy");
        assert!(cmd.contains("thinkterm cli --prefer-mux proxy"), "{}", cmd);
        assert!(cmd.contains("wezterm cli --prefer-mux proxy"), "{}", cmd);
    }

    /// A server is started over ssh where the host's shell is a Unix one,
    /// and only asked for where it is Windows', however the proxy starts.
    #[test]
    fn no_server_is_started_for_a_windows_host() {
        let host = config::SshDomain::default();
        let proxy = |shell, start| Reconnectable::proxy_command(shell, &host, &start);
        for start in [ProxyStart::Auto, ProxyStart::Existing, ProxyStart::Fallback] {
            assert_eq!(
                proxy(HostShell::Plain, start),
                "thinkterm cli --prefer-mux --no-auto-start proxy"
            );
        }
        for shell in [HostShell::Script, HostShell::ThroughSh] {
            assert!(proxy(shell, ProxyStart::Auto).contains("thinkterm cli --prefer-mux proxy"));
            assert!(proxy(shell, ProxyStart::Fallback).contains("thinkterm cli --prefer-mux proxy"));
            assert!(proxy(shell, ProxyStart::Existing).contains(" --no-auto-start proxy"));
        }
        let mut by_hand = host.clone();
        by_hand.override_proxy_command = Some("nc box 22".into());
        assert_eq!(
            Reconnectable::proxy_command(HostShell::Plain, &by_hand, &ProxyStart::Auto),
            "nc box 22"
        );
    }

    /// A proxy that ended for want of a server gives that as the error, and
    /// one that ended otherwise, or said nothing, leaves it as it was.
    #[test]
    fn a_host_that_runs_no_server_is_the_error() {
        let ended = |said: Option<bool>| {
            let (tx, not_running) = smol::channel::bounded(1);
            if let Some(said) = said {
                tx.try_send(said).unwrap();
            }
            drop(tx);
            let end = super::ProxyEnd {
                host: "server-a:22".into(),
                not_running,
                result: Default::default(),
            };
            let reader = end.clone();
            let (on_registration, on_reconnect) =
                smol::block_on(smol::future::zip(end.why(), reader.why()));
            assert_eq!(on_registration, on_reconnect);
            on_reconnect
        };
        let said = ended(Some(true)).unwrap().to_string();
        assert!(said.starts_with("No ThinkTerm session server is running on server-a:22. Open"));
        assert!(!said.contains("  "), "{}", said);
        assert_eq!(ended(Some(false)), None);
        assert_eq!(ended(None), None);
    }

    /// A refusal stays recognisable under the context a caller adds,
    /// and a transport failure is not mistaken for one.
    #[test]
    fn a_server_refusal_is_told_apart_from_a_transport_failure() {
        use anyhow::Context;
        let refused: anyhow::Result<()> = Err(super::RemoteRpcError {
            reason: "Error: pane 9 is not contained by viewport tab 6".to_string(),
        }
        .into());
        let refused = refused
            .with_context(|| "restoring viewport and access state for remote tab 6")
            .unwrap_err();
        assert!(super::RemoteRpcError::is_cause_of(&refused));
        assert_eq!(
            format!("{refused:#}"),
            "restoring viewport and access state for remote tab 6: \
             Error: pane 9 is not contained by viewport tab 6"
        );

        let dropped =
            anyhow::anyhow!("EOF while reading leb128 encoded value").context("decoding a PDU");
        assert!(!super::RemoteRpcError::is_cause_of(&dropped));
    }
}

#[cfg(all(test, unix))]
mod connection_regression_tests {
    use super::*;
    use std::time::Instant;

    fn pair() -> (Reconnectable, Async<std::os::unix::net::UnixStream>) {
        let (client, peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let client = Async::new(client).unwrap();
        let peer = Async::new(peer).unwrap();
        (
            Reconnectable::new(
                ClientDomainConfig::Unix(UnixDomain::default()),
                Some(Box::new(client)),
                StoredPasswords::default(),
            ),
            peer,
        )
    }

    async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
        smol::future::or(future, async {
            smol::Timer::after(Duration::from_secs(3)).await;
            panic!("connection test timed out")
        })
        .await
    }

    #[test]
    fn a_bounded_connection_limits_replies_and_pushes_before_and_after_registration() {
        block_on(async {
            for registered in [false, true] {
                for push in [false, true] {
                    for link in [codec::Link::SameMachine, codec::Link::Network] {
                        let (mut connection, mut peer) = pair();
                        connection.incoming_payload_limit = Some(1024);
                        let (sender, mut receiver) = unbounded();
                        if registered {
                            sender
                                .try_send(ReaderMessage::RegistrationComplete {
                                    connection_generation: 1,
                                })
                                .unwrap();
                        }
                        let (promise, _reply) = bounded(1);
                        sender
                            .try_send(ReaderMessage::SendPdu {
                                pdu: Pdu::Ping(Ping {}),
                                promise,
                                registration_required: false,
                            })
                            .unwrap();
                        let result = within(smol::future::or(
                            client_thread_async(&mut connection, None, 1, &mut receiver),
                            async {
                                let request = Pdu::decode_async(&mut peer, None).await.unwrap();
                                Pdu::WindowTitleChanged(WindowTitleChanged {
                                    window_id: 0,
                                    title: "x".repeat(8192),
                                })
                                .encode_async_over(
                                    &mut peer,
                                    if push { 0 } else { request.serial },
                                    link,
                                )
                                .await
                                .unwrap();
                                std::future::pending().await
                            },
                        ))
                        .await;
                        assert!(
                            format!("{:#}", result.unwrap_err())
                                .contains("more than this connection takes"),
                            "registered={}, push={}, link={:?}",
                            registered,
                            push,
                            link
                        );
                    }
                }
            }
        });
    }

    #[test]
    fn bounded_clients_keep_small_replies_and_ordinary_clients_keep_larger_ones() {
        block_on(async {
            for registered in [false, true] {
                for (limit, bytes) in [(Some(1024), 200), (None, 8192)] {
                    for link in [codec::Link::SameMachine, codec::Link::Network] {
                        let (mut connection, mut peer) = pair();
                        assert_eq!(connection.incoming_payload_limit, None);
                        connection.incoming_payload_limit = limit;
                        let (sender, mut receiver) = unbounded();
                        if registered {
                            sender
                                .try_send(ReaderMessage::RegistrationComplete {
                                    connection_generation: 1,
                                })
                                .unwrap();
                        }
                        let (promise, reply) = bounded(1);
                        sender
                            .try_send(ReaderMessage::SendPdu {
                                pdu: Pdu::Ping(Ping {}),
                                promise,
                                registration_required: false,
                            })
                            .unwrap();
                        let reader = async {
                            let result =
                                client_thread_async(&mut connection, None, 1, &mut receiver).await;
                            panic!("connection ended: {:?}", result);
                        };
                        let server = async {
                            let request = Pdu::decode_async(&mut peer, None).await.unwrap();
                            let response = Pdu::WindowTitleChanged(WindowTitleChanged {
                                window_id: 0,
                                title: "x".repeat(bytes),
                            });
                            response
                                .encode_async_over(&mut peer, request.serial, link)
                                .await
                                .unwrap();
                            assert_eq!(reply.recv().await.unwrap().unwrap(), response);
                        };
                        within(smol::future::or(reader, server)).await;
                    }
                }
            }
        });
    }

    #[test]
    fn retaining_a_refused_client_does_not_retain_its_connection() {
        block_on(async {
            let (connection, mut peer) = pair();
            let client = Client::new(None, connection);
            let ui = ConnectionUI::new_headless();
            let (result, ()) = within(smol::future::zip(
                client.verify_version_compat(&ui),
                async {
                    let request = Pdu::decode_async(&mut peer, None).await.unwrap();
                    assert!(matches!(request.pdu, Pdu::GetCodecVersion(_)));
                    Pdu::GetCodecVersionResponse(GetCodecVersionResponse {
                        codec_vers: CODEC_VERSION - 1,
                        version_string: "fixture-old".into(),
                        server_id: "fixture".into(),
                        executable_path: "/tmp/server".into(),
                        config_file_path: None,
                    })
                    .encode_async(&mut peer, request.serial)
                    .await
                    .unwrap();
                    let mut byte = [0];
                    assert_eq!(peer.read(&mut byte).await.unwrap(), 0);
                },
            ))
            .await;
            assert!(result.unwrap_err().is::<IncompatibleVersionError>());
            assert_eq!(client.connection_phase(), ClientConnectionPhase::Detached);
            // client is deliberately still owned at this point.
            assert!(client.shutdown.is_closed());
        });
    }

    #[test]
    fn dropping_client_handles_cancels_a_partial_read() {
        block_on(async {
            let (mut connection, mut peer) = pair();
            peer.write_all(&[0x80]).await.unwrap();
            let (_sender, mut receiver) = bounded(1);
            let (shutdown, shutdown_rx) = bounded(1);
            let (_abort, abort_rx) = bounded(1);
            let session = run_generation(
                client_thread_async(&mut connection, None, 1, &mut receiver),
                &shutdown_rx,
                &abort_rx,
            );
            let (result, ()) = within(smol::future::zip(session, async {
                smol::Timer::after(Duration::from_millis(20)).await;
                drop(shutdown);
            }))
            .await;
            assert!(result.unwrap_err().is::<NotReconnectableError>());
            let mut byte = [0];
            assert_eq!(within(peer.read(&mut byte)).await.unwrap(), 0);
        });
    }

    #[test]
    fn an_orphaned_generation_is_cancelled_without_a_domain_lookup() {
        block_on(async {
            let (mut connection, mut peer) = pair();
            peer.write_all(&[0x80]).await.unwrap();
            let (_sender, mut receiver) = bounded(1);
            let (_shutdown, shutdown_rx) = bounded(1);
            let (abort, abort_rx) = bounded(1);
            let session = run_generation(
                client_thread_async(&mut connection, None, 7, &mut receiver),
                &shutdown_rx,
                &abort_rx,
            );
            let (result, ()) = within(smol::future::zip(session, async {
                smol::Timer::after(Duration::from_millis(20)).await;
                abort
                    .send(GenerationAbort {
                        reason: "domain has no assigned client".into(),
                        retry: false,
                    })
                    .await
                    .unwrap();
            }))
            .await;
            assert!(matches!(
                result.unwrap_err().downcast_ref::<NotReconnectableError>(),
                Some(NotReconnectableError::DomainWasReplaced(_))
            ));
            let mut byte = [0];
            assert_eq!(within(peer.read(&mut byte)).await.unwrap(), 0);
        });
    }

    #[test]
    fn registration_expires_even_while_pushes_keep_arriving() {
        block_on(async {
            let (mut connection, mut peer) = pair();
            let (_sender, mut receiver) = bounded(1);
            let started = Instant::now();
            let result = within(smol::future::or(
                client_thread_with_registration_timeout(
                    &mut connection,
                    None,
                    1,
                    &mut receiver,
                    Duration::from_millis(50),
                ),
                async {
                    loop {
                        if Pdu::WindowTitleChanged(WindowTitleChanged {
                            window_id: 0,
                            title: "output".into(),
                        })
                        .encode_async(&mut peer, 0)
                        .await
                        .is_err()
                        {
                            return std::future::pending().await;
                        }
                        smol::Timer::after(Duration::from_millis(1)).await;
                    }
                },
            ))
            .await;
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("registration did not complete"));
            assert!(started.elapsed() < Duration::from_secs(2));
        });
    }

    #[test]
    fn requests_past_the_in_flight_limit_wait_instead_of_failing() {
        block_on(async {
            let (mut connection, mut peer) = pair();
            let (sender, mut receiver) = unbounded();
            sender
                .try_send(ReaderMessage::RegistrationComplete {
                    connection_generation: 1,
                })
                .unwrap();
            let mut replies = Vec::new();
            for _ in 0..=PENDING_REQUESTS {
                let (promise, reply) = bounded(1);
                sender
                    .try_send(ReaderMessage::SendPdu {
                        pdu: Pdu::Ping(Ping {}),
                        promise,
                        registration_required: true,
                    })
                    .unwrap();
                replies.push(reply);
            }
            let reader = async {
                let ended = client_thread_async(&mut connection, None, 1, &mut receiver).await;
                panic!("connection ended: {:?}", ended);
            };
            let server = async {
                let mut serials = Vec::new();
                for _ in 0..PENDING_REQUESTS {
                    serials.push(Pdu::decode_async(&mut peer, None).await.unwrap().serial);
                }
                let early = smol::future::or(
                    async { Some(Pdu::decode_async(&mut peer, None).await.unwrap()) },
                    async {
                        smol::Timer::after(Duration::from_millis(100)).await;
                        None
                    },
                )
                .await;
                assert!(early.is_none(), "a request beyond the limit was sent");
                Pdu::Pong(Pong {})
                    .encode_async(&mut peer, serials[0])
                    .await
                    .unwrap();
                let last = Pdu::decode_async(&mut peer, None).await.unwrap();
                assert!(matches!(last.pdu, Pdu::Ping(_)));
                assert!(matches!(replies[0].recv().await.unwrap(), Ok(Pdu::Pong(_))));
                assert!(replies[1..]
                    .iter()
                    .all(|reply| reply.is_empty() && !reply.is_closed()));
            };
            within(smol::future::or(reader, server)).await;
        });
    }

    #[test]
    fn registration_pushes_cannot_exceed_the_decompressed_byte_budget() {
        block_on(async {
            let (mut connection, mut peer) = pair();
            let (_sender, mut receiver) = bounded(1);
            let result = within(smol::future::or(
                client_thread_async(&mut connection, None, 1, &mut receiver),
                async {
                    let pdu = Pdu::WindowTitleChanged(WindowTitleChanged {
                        window_id: 0,
                        title: "x".repeat(1024 * 1024),
                    });
                    for _ in 0..40 {
                        if pdu.encode_async(&mut peer, 0).await.is_err() {
                            break;
                        }
                    }
                    std::future::pending().await
                },
            ))
            .await;
            assert!(format!("{:#}", result.unwrap_err()).contains("byte budget"));
        });
    }

    #[test]
    fn an_oversized_registration_request_fails_alone() {
        let mut barrier = PduRegistrationBarrier::new();
        let (promise, receiver) = bounded(1);
        let pdu = Pdu::WindowTitleChanged(WindowTitleChanged {
            window_id: 0,
            title: "x".repeat(REGISTRATION_BYTES + 1),
        });
        assert!(barrier.submit((pdu, promise), true).is_none());
        let refused = receiver.try_recv().unwrap().unwrap_err();
        assert!(format!("{refused:#}").contains("byte budget"));
        assert_eq!(barrier.bytes, 0);
        let (promise, receiver) = bounded(1);
        assert!(barrier.submit((Pdu::Ping(Ping {}), promise), true).is_none());
        barrier.fail_deferred("cancelled");
        assert_eq!(
            receiver.try_recv().unwrap().unwrap_err().to_string(),
            "cancelled"
        );
        assert_eq!(barrier.bytes, 0);
        assert_eq!(barrier.deferred.capacity(), 0);
    }

    #[test]
    fn registration_flush_preserves_request_order_and_releases_storage() {
        let mut barrier = PduRegistrationBarrier::new();
        for name in ["first", "second"] {
            let (promise, _receiver) = bounded(1);
            let pdu = Pdu::WindowTitleChanged(WindowTitleChanged {
                window_id: 0,
                title: name.into(),
            });
            assert!(barrier.submit((pdu, promise), true).is_none());
        }
        let names: Vec<_> = barrier
            .complete()
            .into_iter()
            .map(|(pdu, _)| match pdu.decode().unwrap().pdu {
                Pdu::WindowTitleChanged(title) => title.title,
                _ => panic!("wrong PDU"),
            })
            .collect();
        assert_eq!(names, ["first", "second"]);
        assert!(barrier.is_complete());
        assert_eq!(barrier.deferred.capacity(), 0);
    }
}
