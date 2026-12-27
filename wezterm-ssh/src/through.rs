//! Connections that go another way than the OS network, as an embedded
//! tailnet reaches its machines, or a WireGuard tunnel of ThinkTerm's own
//! its servers' ranges. Whoever offers such a way registers it with
//! [`set_dialer`] or [`set_wireguard_dialer`]; only connections selecting
//! that network use it.

use crate::config::ConfigMap;
use anyhow::{bail, Context};
use socket2::Socket;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Selects `system` (the default), `tailnet` or `wireguard` for every
/// candidate address.
pub const NETWORK: &str = "thinkterm_network";

/// With `thinkterm_network wireguard`: which tunnel, by its name.
pub const WIREGUARD_TUNNEL: &str = "thinkterm_wireguard";

/// With a tunnel: the configuration of it a connection was set up for
/// (its `config_revision`), put in by [`pin_wireguard_revisions`]. What a
/// password is kept for names it (`mux::ssh::way_of`), and the dial goes
/// only through that same configuration: a tunnel set up again under its
/// name since -- to another server -- is refused rather than used.
pub const WIREGUARD_REVISION: &str = "thinkterm_wireguard_revision";

/// The current configuration of a tunnel, by its name; none when there is
/// no such tunnel.
pub type TunnelRevisions = dyn Fn(&str) -> Option<u64> + Send + Sync;

static TUNNEL_REVISIONS: Mutex<Option<Arc<TunnelRevisions>>> = Mutex::new(None);

/// Registers where the tunnels' configurations are read, for
/// [`pin_wireguard_revisions`].
pub fn set_wireguard_revisions(revisions: Option<Arc<TunnelRevisions>>) {
    *TUNNEL_REVISIONS.lock().unwrap() = revisions;
}

/// Pins `config`, and each of its jump hosts, that go through a WireGuard
/// tunnel to the tunnel's configuration as it is now
/// ([`WIREGUARD_REVISION`]). One already pinned stays as it is.
pub fn pin_wireguard_revisions(config: &mut ConfigMap) {
    let Some(revisions) = TUNNEL_REVISIONS.lock().unwrap().clone() else {
        return;
    };
    let pin = |config: &mut ConfigMap| {
        if config.contains_key(WIREGUARD_REVISION) {
            return;
        }
        if let Ok(Network::WireGuard(tunnel)) = Network::from_config(config) {
            if let Some(revision) = revisions(&tunnel) {
                config.insert(WIREGUARD_REVISION.to_string(), revision.to_string());
            }
        }
    };
    pin(config);
    if let Ok(mut hops) = crate::jump::jump_hosts(config) {
        if !hops.is_empty() {
            hops.iter_mut().for_each(pin);
            crate::jump::set_jump_hosts(config, &hops);
        }
    }
}

/// The configuration of its tunnel `config` was pinned to, if it was.
pub fn wireguard_revision(config: &ConfigMap) -> Option<u64> {
    config.get(WIREGUARD_REVISION)?.trim().parse().ok()
}

/// Use the same history for algorithm selection as for the original
/// host on this tunnel. Looking it up must not create or change a file.
pub(crate) fn tunnel_key_file(config: &ConfigMap, first: &str) -> Option<String> {
    if config.get(NETWORK).map(|network| network.trim()) != Some("wireguard") {
        return None;
    }
    let tunnel = config.get(WIREGUARD_TUNNEL)?.trim();
    if tunnel.is_empty() {
        return None;
    }
    let tunnel: String = tunnel
        .chars()
        .map(
            |c| match c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                true => c,
                false => '_',
            },
        )
        .collect();
    Some(format!("{first}.wireguard-{tunnel}"))
}

/// Where the keys of a host reached through a WireGuard tunnel are kept,
/// when its configuration names no known hosts file of its own: a file of
/// the tunnel's, beside the default one (`known_hosts.wireguard-NAME`).
/// Two tunnels may each carry a different machine at the same private
/// address and port, which one shared file would take for one machine
/// whose key changed. Made, empty, when missing: ssh2 asks about a key
/// only with a file there to keep it in.
pub fn keep_tunnel_keys_apart(config: &mut ConfigMap) {
    if !config.contains_key(WIREGUARD_TUNNEL) {
        return;
    }
    let Some(files) = config.get("userknownhostsfile") else {
        return;
    };
    // Only the files the loader puts in when none are named.
    let files = crate::config::split_file_list(files);
    let [first, second] = files.as_slice() else {
        return;
    };
    if !first.ends_with("/.ssh/known_hosts") || *second != format!("{first}2") {
        return;
    }
    let Some(file) = tunnel_key_file(config, first) else {
        return;
    };
    // Made now for both backends alike; one that cannot be made stops the connection
    // before it signs in (`host_verification`), rather than letting it go on unchecked.
    if let Err(err) = make_known_hosts_file(std::path::Path::new(&file)) {
        log::warn!("{err:#}");
    }
    config.insert(
        "userknownhostsfile".to_string(),
        crate::config::join_file_list(&[file]),
    );
}

/// An empty known_hosts file at `path`, unless there is one, in a folder only its owner opens
/// (made too when missing, as `ssh` makes `~/.ssh`), the file only its owner's.
pub(crate) fn make_known_hosts_file(path: &std::path::Path) -> anyhow::Result<()> {
    if path.exists() {
        return Ok(());
    }
    // Only where `ssh` keeps one: a known_hosts file in a .ssh folder, by its full path. Any
    // other -- a relative path, `none`, a home with a space in it cut in two -- is not made, and
    // the caller stops before anything is sent rather than keep keys in a place nobody reads.
    let in_ssh_folder = path.is_absolute()
        && path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with("known_hosts"))
        && path
            .parent()
            .and_then(|dir| dir.file_name())
            .is_some_and(|dir| dir == ".ssh");
    if !in_ssh_folder {
        anyhow::bail!(
            "{} is no known_hosts file in a .ssh folder: ThinkTerm makes only such a one, \
             so make it first (empty) to keep host keys there",
            path.display()
        );
    }
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        let mut folder = std::fs::DirBuilder::new();
        folder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
        folder
            .create(dir)
            .with_context(|| format!("making {}", dir.display()))?;
    }
    let mut options = std::fs::OpenOptions::new();
    // Never truncated: another process may have made it meanwhile.
    options.write(true).create(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(path)
        .with_context(|| format!("making {}", path.display()))?;
    Ok(())
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Network {
    #[default]
    System,
    Tailnet,
    /// The WireGuard tunnel of this name.
    WireGuard(String),
}

impl Network {
    pub fn from_config(config: &ConfigMap) -> anyhow::Result<Self> {
        let network = match config.get(NETWORK).map(String::as_str) {
            None | Some("system") => return Ok(Self::System),
            Some("tailnet") => Self::Tailnet,
            Some("wireguard") => match config.get(WIREGUARD_TUNNEL).map(|name| name.trim()) {
                Some(name) if !name.is_empty() => Self::WireGuard(name.to_string()),
                _ => bail!("{NETWORK} wireguard needs {WIREGUARD_TUNNEL}, the tunnel's name"),
            },
            Some(value) => {
                bail!("unknown SSH network {value:?}: use system, tailnet or wireguard")
            }
        };
        if config.contains_key("bindaddress")
            || config
                .get("proxycommand")
                .is_some_and(|value| value != "none")
        {
            bail!(
                "{} cannot use BindAddress or ProxyCommand",
                network.describe()
            );
        }
        Ok(network)
    }

    /// The network as a sentence names it.
    pub fn describe(&self) -> String {
        match self {
            Self::System => "the system network".to_string(),
            Self::Tailnet => "the built-in tailnet".to_string(),
            Self::WireGuard(name) => format!("the WireGuard tunnel {name}"),
        }
    }
}

/// Which IP addresses a connection may use, as AddressFamily in the SSH
/// config says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressFamily {
    Any,
    Inet,
    Inet6,
}

/// Given one of the addresses a host is tried at -- its own as the SSH
/// config resolved it, or one of its others (see crate::addresses) -- the
/// IP addresses the connection may use, the ConnectTimeout if one is set,
/// and a probe that turns true once the session is closed (so a slow dial
/// can give up): a connected socket, why there is none, or None when the
/// node cannot reach that host. None never falls back to the OS.
pub type Dialer = dyn Fn(
        &str,
        u16,
        AddressFamily,
        Option<Duration>,
        &dyn Fn() -> bool,
    ) -> Option<anyhow::Result<Socket>>
    + Send
    + Sync;

static DIALER: Mutex<Option<Arc<Dialer>>> = Mutex::new(None);

/// Registers the way sessions selecting the embedded tailnet connect.
pub fn set_dialer(dialer: Option<Arc<Dialer>>) {
    *DIALER.lock().unwrap() = dialer;
}

/// A [`Dialer`] for WireGuard tunnels, given the tunnel's name first, and
/// the configuration of it to hold to if one was pinned
/// ([`WIREGUARD_REVISION`]): a connected socket, or why there is none. It
/// never falls back to the OS.
pub type TunnelDialer = dyn Fn(
        &str,
        Option<u64>,
        &str,
        u16,
        AddressFamily,
        Option<Duration>,
        &dyn Fn() -> bool,
    ) -> anyhow::Result<Socket>
    + Send
    + Sync;

static TUNNEL_DIALER: Mutex<Option<Arc<TunnelDialer>>> = Mutex::new(None);

/// Registers the way sessions selecting a WireGuard tunnel connect.
pub fn set_wireguard_dialer(dialer: Option<Arc<TunnelDialer>>) {
    *TUNNEL_DIALER.lock().unwrap() = dialer;
}

/// The tunnel `tunnel`'s connection to `host:port`.
pub(crate) fn dial_wireguard(
    tunnel: &str,
    revision: Option<u64>,
    host: &str,
    port: u16,
    family: AddressFamily,
    timeout: Option<Duration>,
    closed: &dyn Fn() -> bool,
) -> anyhow::Result<Socket> {
    let dialer = TUNNEL_DIALER
        .lock()
        .unwrap()
        .clone()
        .context("WireGuard tunnels are unavailable in this program")?;
    dialer(tunnel, revision, host, port, family, timeout, closed).with_context(|| {
        format!("{host}:{port} is not reachable through the WireGuard tunnel {tunnel}")
    })
}

/// The registered dialer's connection to `host:port` for a connection that
/// is no SSH session's -- the TLS one a domain bootstrapped over SSH makes
/// to the same machine. None only when the system network was selected.
/// Through a tunnel, `revision` is the configuration of it to hold to, as
/// the SSH session that bootstrapped it held to it (`wireguard_revision`).
pub fn dial_registered(
    network: &Network,
    revision: Option<u64>,
    host: &str,
    port: u16,
    timeout: Option<Duration>,
) -> Option<anyhow::Result<Socket>> {
    match network {
        Network::System => None,
        Network::Tailnet => Some(dial(host, port, AddressFamily::Any, timeout, &|| false)),
        Network::WireGuard(tunnel) => Some(dial_wireguard(
            tunnel,
            revision,
            host,
            port,
            AddressFamily::Any,
            timeout,
            &|| false,
        )),
    }
}

/// The selected tailnet's connection to `host:port`. A missing node or an
/// unknown host ends the attempt on that network.
pub(crate) fn dial(
    host: &str,
    port: u16,
    family: AddressFamily,
    timeout: Option<Duration>,
    closed: &dyn Fn() -> bool,
) -> anyhow::Result<Socket> {
    let dialer = DIALER
        .lock()
        .unwrap()
        .clone()
        .context("the embedded tailnet is unavailable")?;
    dialer(host, port, family, timeout, closed)
        .with_context(|| format!("{host}:{port} is not reachable through the embedded tailnet"))?
}

/// Datagrams through the embedded tailnet between a port of this machine's
/// own there and `SocketAddr`, which is to be the address, of its family,
/// of the machine the name (as the SSH config has it) stands for there:
/// the local stream that carries them, framed as `thinkterm_quic::relay`
/// reads them, and the node's address they go from; why there are none; or
/// None when the tailnet has no such machine at that address. Given the
/// time the node has to find the machine, and a probe that turns true once
/// the asker has gone. Never the OS's network.
pub type DatagramDialer = dyn Fn(
        &str,
        std::net::SocketAddr,
        Duration,
        &dyn Fn() -> bool,
    ) -> Option<anyhow::Result<(Socket, std::net::SocketAddr)>>
    + Send
    + Sync;

static DATAGRAM_DIALER: Mutex<Option<Arc<DatagramDialer>>> = Mutex::new(None);

/// Registers the way datagrams go through the embedded tailnet.
pub fn set_datagram_dialer(dialer: Option<Arc<DatagramDialer>>) {
    *DATAGRAM_DIALER.lock().unwrap() = dialer;
}

/// Datagrams through `network` to `to`, the address of the machine `host`
/// names there (see [`DatagramDialer`]). Only the embedded tailnet carries
/// them; any other network is refused rather than left to the OS.
pub fn dial_datagrams(
    network: &Network,
    host: &str,
    to: std::net::SocketAddr,
    timeout: Duration,
    closed: &dyn Fn() -> bool,
) -> anyhow::Result<(Socket, std::net::SocketAddr)> {
    if *network != Network::Tailnet {
        bail!("{} carries no datagrams of ThinkTerm's", network.describe());
    }
    let dialer = DATAGRAM_DIALER
        .lock()
        .unwrap()
        .clone()
        .context("the embedded tailnet is unavailable")?;
    dialer(host, to, timeout, closed)
        .with_context(|| format!("{to} is not {host}'s address in the embedded tailnet"))?
}

/// How this machine's mux server takes QUIC in through the embedded
/// tailnet, for the clients that reached its sshd through it: the node
/// hands sshd each connection over loopback, so the SSH session names a
/// loopback client, and only the node knows where it came from.
pub trait TailnetArrivals: Send + Sync {
    /// Where the SSH connection that reached sshd from `from` -- the
    /// loopback address its session names as the client's -- came in: this
    /// machine's address in the tailnet, and the client's. None for one
    /// that did not come through the tailnet, or when no node answers.
    fn arrival(
        &self,
        from: std::net::SocketAddr,
    ) -> Option<(std::net::SocketAddr, std::net::SocketAddr)>;

    /// Datagrams to and from this machine's address `ip` in the tailnet, at
    /// the first port of `ports` free there: the local stream that carries
    /// them, framed as `thinkterm_quic::relay` reads them, each from the
    /// node with where it came from, and where they are.
    fn listen(
        &self,
        ip: std::net::IpAddr,
        ports: std::ops::RangeInclusive<u16>,
    ) -> anyhow::Result<(Socket, std::net::SocketAddr)>;
}

static TAILNET_ARRIVALS: Mutex<Option<Arc<dyn TailnetArrivals>>> = Mutex::new(None);

/// Registers how the mux server of this process takes QUIC in through the
/// embedded tailnet.
pub fn set_tailnet_arrivals(arrivals: Option<Arc<dyn TailnetArrivals>>) {
    *TAILNET_ARRIVALS.lock().unwrap() = arrivals;
}

/// How this process takes QUIC in through the embedded tailnet, if it was
/// registered.
pub fn tailnet_arrivals() -> Option<Arc<dyn TailnetArrivals>> {
    TAILNET_ARRIVALS.lock().unwrap().clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Only a known_hosts file in a .ssh folder is made, as `ssh` makes one; any other is refused,
    // and nothing is made for it.
    #[test]
    fn only_a_known_hosts_file_in_a_ssh_folder_is_made() {
        let home = assert_fs::TempDir::new().unwrap();
        let made = home.path().join(".ssh").join("known_hosts.wireguard-home");
        make_known_hosts_file(&made).unwrap();
        assert!(made.is_file());
        for refused in [
            std::path::PathBuf::from("~/.ssh/known_hosts"),
            std::path::PathBuf::from("none"),
            home.path().join("John"),
            home.path().join("keys").join("known_hosts"),
        ] {
            assert!(make_known_hosts_file(&refused).is_err(), "{:?}", refused);
            assert!(!refused.exists(), "{:?}", refused);
        }
        assert!(!std::path::Path::new("~").exists());
    }

    fn config(pairs: &[(&str, &str)]) -> ConfigMap {
        pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn a_tunnel_s_host_keys_are_kept_apart_unless_a_file_is_named() {
        let home = assert_fs::TempDir::new().unwrap();
        std::fs::create_dir(home.path().join(".ssh")).unwrap();
        let first = format!("{}/.ssh/known_hosts", home.path().display());
        let default = format!("{first} {first}2");
        let kept = |pairs: &[(&str, &str)]| {
            let mut config = config(pairs);
            keep_tunnel_keys_apart(&mut config);
            config
                .get("userknownhostsfile")
                .cloned()
                .unwrap_or_default()
        };

        let tunnel = kept(&[
            (NETWORK, "wireguard"),
            (WIREGUARD_TUNNEL, "home"),
            ("userknownhostsfile", &default),
        ]);
        assert_eq!(tunnel, format!("{first}.wireguard-home"));
        assert!(
            std::path::Path::new(&tunnel).exists(),
            "made, for ssh2 to ask"
        );
        let other = kept(&[
            (NETWORK, "wireguard"),
            (WIREGUARD_TUNNEL, "lab/../x"),
            ("userknownhostsfile", &default),
        ]);
        assert_eq!(other, format!("{first}.wireguard-lab_.._x"));

        // The system's network, and a file the configuration names, as they are.
        let system = kept(&[("userknownhostsfile", &default)]);
        assert_eq!(system, default);
        let named = kept(&[
            (NETWORK, "wireguard"),
            (WIREGUARD_TUNNEL, "home"),
            ("userknownhostsfile", "/etc/lab_known_hosts"),
        ]);
        assert_eq!(named, "/etc/lab_known_hosts");
    }
}
