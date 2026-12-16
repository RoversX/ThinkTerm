//! Joining a tailnet from inside ThinkTerm, without the Tailscale app: a node
//! of Tailscale's own Rust implementation, held by `thinkterm-tailnet`, a
//! program the machine's mux server keeps running for it.
//!
//! The settings file says whether the machine joins; while it does, the mux
//! server keeps `thinkterm-tailnet` running ([`keep_node`]), which holds the
//! node ([`follow`], with the `node` feature) and reports what the node is
//! doing to a file the app and `thinkterm tailnet` read. The node runs in a
//! process of its own so that whatever goes wrong in the library -- a panic
//! that aborts, a loop that spins, memory that grows -- stays out of the
//! process the terminal sessions live in. SSH connections to the tailnet's
//! machines go through the node ([`use_for_ssh`]) from any ThinkTerm process
//! on the machine, the mux server's included: they ask `thinkterm-tailnet`
//! for them on a socket, and need nothing of the library. The node also
//! takes SSH connections from the tailnet to this machine's own sshd when
//! `thinkterm tailnet up --serve-ssh` said to ([`Settings::serve_ssh`]), and
//! connections to the other ports `thinkterm tailnet serve add` opened, each
//! handed to the same port here ([`Settings::serve_ports`]); nothing else.

pub mod forward;
mod settings;
mod status;
#[cfg(windows)]
mod windows;

#[cfg(all(
    feature = "node",
    any(target_os = "macos", target_os = "linux", target_os = "windows")
))]
mod holder;
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
mod keeper;
// The node itself is thinkterm-tailnet-engine's: the one caller of the
// library, which a phone's app holds too.
#[cfg(all(
    feature = "node",
    any(target_os = "macos", target_os = "linux", target_os = "windows")
))]
pub(crate) use thinkterm_tailnet_engine::datagrams;
#[cfg(all(
    feature = "node",
    any(target_os = "macos", target_os = "linux", target_os = "windows")
))]
pub(crate) use thinkterm_tailnet_engine::node;
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
mod proxy;

#[cfg(all(
    feature = "node",
    any(target_os = "macos", target_os = "linux", target_os = "windows")
))]
pub use holder::{follow, is_following, is_off};
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
pub use keeper::{keep_node, keep_node_also_while, keep_node_for, will_hold};
pub use settings::{
    load, load_summary, served_ports, Settings, Summary, MAX_SERVED_PORTS, SSH_PORT,
};
pub use status::Family;
pub use status::{read_live_report, Peer, Report, Status};

/// What the machine's other networks share with the tailnet: WireGuard's
/// tunnels (thinkterm-wireguard) are held by the same process, reached the
/// same way, on a socket of their own beside the tailnet's, and kept in
/// files beside its settings, private to this user the same way.
pub mod shared {
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    pub use crate::keeper::wait_out_takeover;
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    pub use crate::proxy::{ask_with, widen, Asked};
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    pub use crate::settings::{stamp, Stamp};
    pub use crate::settings::{check_writer_of, create_private_dir, write_private};
    pub use crate::status::{family, process_is_running, socket_answers};
    #[cfg(windows)]
    pub use crate::windows::is_this_users;
}

/// Nothing to hold where the library does not run.
#[cfg(all(
    feature = "node",
    not(any(target_os = "macos", target_os = "linux", target_os = "windows"))
))]
pub fn follow(changed: impl Fn() + Send + Sync + 'static) {
    let _ = changed;
}

/// Nothing is held where the library does not run, so nothing is to let go.
#[cfg(all(
    feature = "node",
    not(any(target_os = "macos", target_os = "linux", target_os = "windows"))
))]
pub fn is_off() -> bool {
    true
}

/// Nothing follows the settings where the library does not run.
#[cfg(all(
    feature = "node",
    not(any(target_os = "macos", target_os = "linux", target_os = "windows"))
))]
pub fn is_following() -> bool {
    false
}

/// Nothing to keep running where the library does not run.
#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub fn keep_node() {}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub fn keep_node_for(_: &str) {}

/// Nothing else to keep running for where the library does not run.
#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub fn keep_node_also_while(wanted: fn() -> bool) {
    let _ = wanted;
}

/// Nothing to take over where the library does not run.
#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub fn will_hold() {}

use anyhow::{Context, Result};
use std::net::SocketAddr;
use std::time::Duration;

/// Whether this build can join a tailnet: the library runs on macOS, Linux
/// and Windows only.
pub const SUPPORTED: bool = cfg!(any(
    target_os = "macos",
    target_os = "linux",
    target_os = "windows"
));

/// How long a connection waits for the other machine when the caller sets
/// no limit of its own.
const DIAL_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a connection selecting the tailnet waits for `thinkterm-tailnet`
/// to take up the node: just after the switch was turned on, or while it
/// starts with the mux server at login.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
const HOLDER_WAIT: Duration = Duration::from_secs(15);

/// Tailscale's own control server, where a node goes when none is set.
const DEFAULT_CONTROL_SERVER: &str = "https://controlplane.tailscale.com";

/// The capability version the key is asked for with: the one the library
/// speaks (ts_control's `CapabilityVersion::CURRENT`). A control server
/// sends its key the same way to every recent one.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
const KEY_VERSION: &str = "130";

/// Changes the settings file: reads it afresh, applies `change`, writes it
/// back and has this process act on it at once if it holds the node. Blank
/// fields are stored as absent (see [`Settings::normalize`]) and the control
/// server in one spelling (see [`control_url_as_kept`]). Settings a node is
/// to start on are not stored unless one could; leaving never needs usable
/// ones.
pub fn update(change: impl FnOnce(&mut Settings)) -> Result<Settings> {
    update_if(|settings| {
        change(settings);
        true
    })?
    .ok_or_else(|| anyhow::anyhow!("the tailnet settings were not saved"))
}

/// Changes the settings file as [`update`] does, if `change` -- which sees
/// the file as it is under the lock -- says to: one it turns down, by
/// returning false, leaves the file as it was, its revision included, and
/// gives None.
pub fn update_if(change: impl FnOnce(&mut Settings) -> bool) -> Result<Option<Settings>> {
    // Serializes this process's read-modify-write of the file; the file
    // lock does the same between processes.
    static SETTINGS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    settings::check_writer()?;
    let settings = {
        let _guard = SETTINGS.lock().unwrap();
        let _locked = settings::lock_for_update()?;
        let mut settings = settings::load()?;
        let before = settings.clone();
        let saved_url = settings.control_url.clone();
        if !change(&mut settings) {
            return Ok(None);
        }
        settings.normalize();
        // Only an address that is new, or that a node is to start on, has
        // to be one: an address broken by hand does not keep the node on.
        if settings.enabled || settings.control_url != saved_url {
            settings.control_url = match &settings.control_url {
                Some(url) => control_url_as_kept(url)?,
                None => None,
            };
        }
        settings.close_ports_unless_same_tailnet(&before);
        settings.revision = settings.revision.wrapping_add(1);
        settings::save(&settings)?;
        settings
    };
    #[cfg(all(
        feature = "node",
        any(target_os = "macos", target_os = "linux", target_os = "windows")
    ))]
    holder::settings_changed();
    Ok(Some(settings))
}

/// Whether two control server addresses, as the settings or `--control-url`
/// give them, name the same server: written another way, or Tailscale's own
/// named or left out. An address that is none names no server, not even
/// the same one twice.
pub fn same_control_server(a: &Option<String>, b: &Option<String>) -> bool {
    let named = |url: &Option<String>| match url.as_deref() {
        Some(text) => match control_url_as_kept(text) {
            Ok(Some(url)) => Some(url),
            Ok(None) => control_url_as_kept(DEFAULT_CONTROL_SERVER).ok().flatten(),
            Err(_) => None,
        },
        None => control_url_as_kept(DEFAULT_CONTROL_SERVER).ok().flatten(),
    };
    matches!((named(a), named(b)), (Some(a), Some(b)) if a == b)
}

/// A control server's address as the settings keep it: None for
/// Tailscale's own (blank), else in one spelling, so that the same server
/// typed two ways is no change and restarts nothing. Only HTTPS: the
/// library asks a control server for its key over HTTPS whatever the
/// address says, so one reached by plain HTTP would never let a node in.
pub fn control_url_as_kept(text: &str) -> Result<Option<String>> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let url = control_url(text)?;
    if url.scheme() != "https" {
        anyhow::bail!(
            "the control server address {text:?}: a control server is reached over HTTPS"
        );
    }
    Ok(Some(url.to_string()))
}

pub(crate) use thinkterm_tailnet_engine::control_url;

/// Whether a control server answers at `text` -- Tailscale's own when it is
/// empty -- the way it answers a node about to join: with its key, over
/// HTTPS. Takes up to 15 seconds.
pub fn check_control_server(text: &str) -> Result<()> {
    let url = match text.trim() {
        "" => control_url(DEFAULT_CONTROL_SERVER)?,
        text => control_url(text)?,
    };
    fetch_control_key(&url).with_context(|| format!("the control server at {url}"))
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
fn fetch_control_key(url: &url::Url) -> Result<()> {
    use std::convert::TryFrom;
    let mut key_url = url.join("/key")?;
    // Over HTTPS whatever the address says, as the node asks.
    key_url
        .set_scheme("https")
        .map_err(|()| anyhow::anyhow!("not an address HTTPS can reach"))?;
    key_url.query_pairs_mut().append_pair("v", KEY_VERSION);
    let uri = http_req::uri::Uri::try_from(key_url.as_str())?;
    let mut body = Vec::new();
    let response = http_req::request::Request::new(&uri)
        .timeout(Duration::from_secs(15))
        .send(&mut body)?;
    if !response.status_code().is_success() {
        anyhow::bail!(
            "it answered HTTP {} {}",
            response.status_code(),
            response.reason()
        );
    }
    let keys: serde_json::Value =
        serde_json::from_slice(&body).context("it sent no key it could be told by")?;
    match keys.get("publicKey").and_then(|key| key.as_str()) {
        Some(key) if !key.is_empty() => Ok(()),
        _ => anyhow::bail!("it sent no key"),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn fetch_control_key(_url: &url::Url) -> Result<()> {
    anyhow::bail!("joining a tailnet is not supported on this platform")
}

/// Registers the tailnet for SSH connections that explicitly select it.
/// For the app and `thinkterm`.
pub fn use_for_ssh() {
    if !SUPPORTED {
        return;
    }
    wezterm_ssh::set_dialer(Some(std::sync::Arc::new(
        |host: &str, port: u16, family, timeout, cancelled: &dyn Fn() -> bool| {
            dial(host, port, status::family(family), timeout, cancelled)
        },
    )));
    // QUIC to the hosts signed in to through it (wezterm-client's
    // quic_way), where that is turned on.
    wezterm_ssh::set_datagram_dialer(Some(std::sync::Arc::new(
        |host: &str, to: SocketAddr, timeout: Duration, cancelled: &dyn Fn() -> bool| {
            dial_datagrams(host, to, timeout, false, cancelled)
        },
    )));
}

/// [`use_for_ssh`] for the mux server: through whichever process holds the
/// node, once the predecessor's node has gone after a takeover (see
/// `server_dial`). The server also takes QUIC in through the node, for the
/// clients that came in to this machine's sshd through it
/// (`wezterm_ssh::TailnetArrivals`).
pub fn use_for_ssh_in_server() {
    if !SUPPORTED {
        return;
    }
    wezterm_ssh::set_dialer(Some(std::sync::Arc::new(
        |host: &str, port: u16, family, timeout, cancelled: &dyn Fn() -> bool| {
            server_dial(host, port, status::family(family), timeout, cancelled)
        },
    )));
    wezterm_ssh::set_datagram_dialer(Some(std::sync::Arc::new(
        |host: &str, to: SocketAddr, timeout: Duration, cancelled: &dyn Fn() -> bool| {
            dial_datagrams(host, to, timeout, true, cancelled)
        },
    )));
    wezterm_ssh::set_tailnet_arrivals(Some(std::sync::Arc::new(ThroughTheNode)));
}

/// Datagrams through the selected tailnet between a port of this machine's
/// own there and `to`, the address of the machine `host` names in it (see
/// `wezterm_ssh::DatagramDialer`), as `dial` and `server_dial` make
/// connections (`in_server`). None means the node has no such machine at
/// that address, or none answered in time.
pub(crate) fn dial_datagrams(
    host: &str,
    to: SocketAddr,
    timeout: Duration,
    in_server: bool,
    cancelled: &dyn Fn() -> bool,
) -> Option<Result<(socket2::Socket, SocketAddr)>> {
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    {
        if !load_summary().is_ok_and(|settings| settings.enabled) {
            return None;
        }
        let started = std::time::Instant::now();
        if in_server && !keeper::wait_out_takeover(timeout, cancelled) {
            return None;
        }
        let left = timeout.saturating_sub(started.elapsed());
        let path = settings::socket_path().ok()?;
        datagrams_through_holder_at(&path, host, to, left, cancelled)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (host, to, timeout, in_server, cancelled);
        None
    }
}

/// `dial_datagrams`, with where the holder listens passed in.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
fn datagrams_through_holder_at(
    path: &std::path::Path,
    host: &str,
    to: SocketAddr,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Option<Result<(socket2::Socket, SocketAddr)>> {
    of_holder_at(timeout, cancelled, |left| {
        let ask = proxy::Ask::DatagramsTo {
            host: host.to_string(),
            ip: to.ip(),
            port: to.port(),
            timeout_ms: u64::try_from(left.as_millis()).unwrap_or(u64::MAX),
        };
        proxy::ask_datagrams(path, &ask, left, cancelled)
    })
}

/// How long the mux server waits for the node to say where an SSH
/// connection came in, or to open a port for QUIC: it answers at once.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
const NODE_ANSWER_WAIT: Duration = Duration::from_secs(3);

/// The mux server's way of taking QUIC in through the node: asking
/// whichever process holds it.
struct ThroughTheNode;

impl wezterm_ssh::TailnetArrivals for ThroughTheNode {
    fn arrival(&self, from: SocketAddr) -> Option<(SocketAddr, SocketAddr)> {
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        {
            if !load_summary().is_ok_and(|settings| settings.enabled) {
                return None;
            }
            let path = settings::socket_path().ok()?;
            match proxy::ask_ssh_arrival(&path, from, NODE_ANSWER_WAIT) {
                proxy::Asked::Answered(Some(Ok(arrival))) => Some(arrival),
                proxy::Asked::Answered(Some(Err(err))) => {
                    log::warn!("tailnet: asking where an SSH connection came in: {err:#}");
                    None
                }
                _ => None,
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = from;
            None
        }
    }

    fn listen(
        &self,
        ip: std::net::IpAddr,
        ports: std::ops::RangeInclusive<u16>,
    ) -> Result<(socket2::Socket, SocketAddr)> {
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
        {
            let path = settings::socket_path()?;
            let ask = proxy::Ask::DatagramsAt {
                ip,
                min_port: *ports.start(),
                max_port: *ports.end(),
            };
            match proxy::ask_datagrams(&path, &ask, NODE_ANSWER_WAIT, &|| false) {
                proxy::Asked::Answered(Some(listening)) => listening,
                proxy::Asked::Answered(None) => {
                    anyhow::bail!("the tailnet's node did not answer in time")
                }
                proxy::Asked::Nobody => anyhow::bail!("no process here holds the tailnet's node"),
                proxy::Asked::Gone => anyhow::bail!("the tailnet's node is on its way out"),
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = (ip, ports);
            anyhow::bail!("joining a tailnet is not supported on this platform")
        }
    }
}

/// A connection to `host:port` through the selected tailnet. Its machine
/// list alone resolves the name. None means the node cannot reach it;
/// the SSH dialer reports that as an error, without trying system DNS.
/// Blocks while connecting, and gives up soon after `cancelled` says so.
///
/// For the app and `thinkterm`: it asks `thinkterm-tailnet`, and refers to
/// nothing of the node itself, so that they link none of it.
pub(crate) fn dial(
    host: &str,
    port: u16,
    family: Family,
    timeout: Option<Duration>,
    cancelled: &dyn Fn() -> bool,
) -> Option<Result<socket2::Socket>> {
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    {
        through_holder(
            host,
            port,
            family,
            timeout.unwrap_or(DIAL_TIMEOUT),
            cancelled,
        )
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (host, port, family, timeout, cancelled, DIAL_TIMEOUT);
        None
    }
}

/// `dial` for the mux server. During a takeover, it waits for the
/// predecessor's node to go, rather than go through it and end with it (see
/// `keeper::wait_out_takeover`).
pub(crate) fn server_dial(
    host: &str,
    port: u16,
    family: Family,
    timeout: Option<Duration>,
    cancelled: &dyn Fn() -> bool,
) -> Option<Result<socket2::Socket>> {
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    {
        let timeout = timeout.unwrap_or(DIAL_TIMEOUT);
        let started = std::time::Instant::now();
        if !keeper::wait_out_takeover(timeout, cancelled) {
            return None;
        }
        let left = timeout.saturating_sub(started.elapsed());
        through_holder(host, port, family, left, cancelled)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (host, port, family, timeout, cancelled);
        None
    }
}

/// A connection through the process holding the selected node. While
/// nobody holds it, or the node it holds is on its way out, the connection
/// waits for a holder within its timeout.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
fn through_holder(
    host: &str,
    port: u16,
    family: Family,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Option<Result<socket2::Socket>> {
    if !load_summary().is_ok_and(|settings| settings.enabled) {
        return None;
    }
    let path = settings::socket_path().ok()?;
    through_holder_at(&path, host, port, family, timeout, cancelled)
}

/// `through_holder`, with where the holder listens passed in.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
fn through_holder_at(
    path: &std::path::Path,
    host: &str,
    port: u16,
    family: Family,
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
) -> Option<Result<socket2::Socket>> {
    of_holder_at(timeout, cancelled, |left| {
        proxy::ask(path, host, port, family, left, cancelled)
    })
}

/// What the process holding the selected node answers `ask`, given what
/// is left of `timeout`. While nobody holds it, or the node it holds is on
/// its way out, it is asked again, within its timeout and HOLDER_WAIT.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
fn of_holder_at<T>(
    timeout: Duration,
    cancelled: &dyn Fn() -> bool,
    ask: impl Fn(Duration) -> proxy::Asked<T>,
) -> Option<Result<T>> {
    // One time for all of it: waiting for a holder, and what the holder
    // does with what is left.
    let started = std::time::Instant::now();
    let deadline = started + timeout.min(HOLDER_WAIT);
    loop {
        let left = timeout.saturating_sub(started.elapsed());
        if let proxy::Asked::Answered(answered) = ask(left) {
            return answered;
        }
        if cancelled() || std::time::Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(
            deadline
                .saturating_duration_since(std::time::Instant::now())
                .min(Duration::from_millis(200)),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_control_server_is_the_same_however_it_is_written() {
        let url = |text: &str| Some(text.to_string());
        assert!(same_control_server(
            &url("https://headscale.example.com"),
            &url("headscale.example.com/")
        ));
        assert!(same_control_server(&None, &url("https://controlplane.tailscale.com")));
        assert!(same_control_server(&None, &url("  ")));
        assert!(same_control_server(&None, &None));
        assert!(!same_control_server(&None, &url("https://headscale.example.com")));
        assert!(!same_control_server(
            &url("https://a.example.com"),
            &url("https://b.example.com")
        ));
        // No server at all is not the same as itself.
        assert!(!same_control_server(&url("http://a.example.com"), &url("http://a.example.com")));
    }

    #[test]
    fn control_urls_get_a_scheme_when_typed_without() {
        assert_eq!(
            control_url("headscale.example.com").unwrap().as_str(),
            "https://headscale.example.com/"
        );
        assert_eq!(
            control_url(" http://headscale.example.com:8080 ")
                .unwrap()
                .as_str(),
            "http://headscale.example.com:8080/"
        );
        assert!(control_url("https://").is_err());
        assert_eq!(control_url_as_kept("  ").unwrap(), None);
        assert_eq!(
            control_url_as_kept("headscale.example.com").unwrap(),
            Some("https://headscale.example.com/".to_string())
        );
        // The key would be asked for over HTTPS all the same.
        assert!(control_url_as_kept("http://headscale.example.com:8080").is_err());
    }

    // What a holder listens with: AF_UNIX on Windows too (see proxy).
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    use std::os::unix::net::UnixListener;
    #[cfg(target_os = "windows")]
    use wezterm_uds::UnixListener;

    /// Where a holder would listen, in a folder of its own: socket paths
    /// are short, and the default temp dir on macOS is not.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn temp_socket() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::Builder::new()
            .prefix("tt-")
            .tempdir_in("/tmp")
            .unwrap();
        let path = dir.path().join("tailnet.sock");
        (dir, path)
    }

    #[cfg(target_os = "windows")]
    fn temp_socket() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::Builder::new().prefix("tt-").tempdir().unwrap();
        let path = dir.path().join("tailnet.sock");
        (dir, path)
    }

    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    #[test]
    fn a_tailnet_host_waits_for_the_server_to_take_up_the_node() {
        use std::io::{Read, Write};
        let (_dir, path) = temp_socket();
        let late = path.clone();
        let holder = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            let listener = UnixListener::bind(&late).unwrap();
            let (mut stream, _) = listener.accept().unwrap();
            let mut byte = [0u8; 1];
            while stream.read(&mut byte).unwrap() == 1 && byte[0] != b'\n' {}
            stream.write_all(b"none\n").unwrap();
        });
        let started = std::time::Instant::now();
        let dialed = through_holder_at(
            &path,
            "server-a",
            22,
            Family::Any,
            Duration::from_secs(5),
            &|| false,
        );
        // The holder's own answer, once it was there to give one.
        assert!(dialed.is_none());
        assert!(started.elapsed() >= Duration::from_millis(300));
        holder.join().unwrap();
    }

    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    #[test]
    fn a_connection_is_asked_again_of_the_node_in_the_place_of_one_that_went() {
        use std::io::{Read, Write};
        let (_dir, path) = temp_socket();
        let listener = UnixListener::bind(&path).unwrap();
        let holder = std::thread::spawn(move || {
            // The node on its way out takes the request and answers nothing.
            let (mut going, _) = listener.accept().unwrap();
            let mut byte = [0u8; 1];
            while going.read(&mut byte).unwrap() == 1 && byte[0] != b'\n' {}
            drop(going);
            let (mut stream, _) = listener.accept().unwrap();
            while stream.read(&mut byte).unwrap() == 1 && byte[0] != b'\n' {}
            stream.write_all(b"ok\n").unwrap();
            // The connection carries on until the asker is done with it.
            let _ = stream.read(&mut byte);
        });
        let dialed = through_holder_at(
            &path,
            "server-a",
            22,
            Family::Any,
            Duration::from_secs(5),
            &|| false,
        );
        match dialed {
            Some(Ok(connection)) => drop(connection),
            Some(Err(err)) => panic!("no connection: {err:#}"),
            None => panic!("no connection"),
        }
        holder.join().unwrap();
    }

    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
    #[test]
    fn a_closed_session_does_not_wait() {
        let (_dir, path) = temp_socket();
        let started = std::time::Instant::now();
        let dialed = through_holder_at(
            &path,
            "server-a",
            22,
            Family::Any,
            Duration::from_secs(5),
            &|| true,
        );
        assert!(dialed.is_none());
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
