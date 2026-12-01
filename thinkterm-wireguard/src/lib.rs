//! Plain WireGuard tunnels for ThinkTerm's own connections, beside the
//! built-in tailnet: a standard `.conf` imported under a name, no control
//! server and no relay. A host selects a tunnel by that name
//! (`thinkterm_network wireguard` with `thinkterm_wireguard <name>`), and
//! its SSH connection then goes through the tunnel and nowhere else.
//!
//! The settings file keeps the tunnels and whether each is on ([`settings`]).
//! While any is, the mux server keeps `thinkterm-tailnet` running -- the
//! program that holds the tailnet's node -- and it holds the tunnels too
//! ([`follow`], with the `engine` feature), one process on the machine at a
//! time, since two on one key would take the tunnel from each other. The
//! machine's other ThinkTerm processes reach it on a socket of its own
//! ([`dial`]), as they reach the tailnet's node, and need nothing of the
//! engine. What the tunnels are doing goes to a report they read
//! ([`read_live_report`]).

pub mod config;
#[cfg(feature = "engine")]
pub mod engine;
#[cfg(all(
    feature = "engine",
    any(target_os = "macos", target_os = "linux", target_os = "windows")
))]
mod holder;
pub mod report;
pub mod settings;

#[cfg(all(
    feature = "engine",
    any(target_os = "macos", target_os = "linux", target_os = "windows")
))]
pub use holder::{follow, is_following, is_off};
pub use report::{read_live_report, PeerReport, Report, TunnelReport, TunnelState};
pub use settings::{load_summary, wanted, Imported, Summary};

use anyhow::{anyhow, Result};
use std::time::Duration;

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
#[derive(serde::Serialize, serde::Deserialize)]
struct DialRequest {
    // Older holders accept a bare name. The object requires both sides to
    // understand revisions before this request can ever open a connection.
    tunnel: SelectedTunnel,
    host: String,
    port: u16,
    family: thinkterm_tailnet::Family,
    timeout_ms: u64,
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
#[derive(serde::Serialize, serde::Deserialize)]
struct SelectedTunnel {
    name: String,
    /// The import of the configuration the caller saw: a connection goes
    /// through that one or none.
    config_revision: u64,
}

/// Whether this build carries WireGuard tunnels: where the process that
/// holds them runs, as the tailnet's node does.
pub const SUPPORTED: bool = thinkterm_tailnet::SUPPORTED;

/// How long a connection waits for the other machine when the caller sets
/// no limit of its own.
const DIAL_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a connection waits for `thinkterm-tailnet` to take up the
/// tunnels: just after one was turned on, or while it starts with the mux
/// server at login.
const HOLDER_WAIT: Duration = Duration::from_secs(15);

/// Nothing holds the tunnels where the engine does not run.
#[cfg(all(
    feature = "engine",
    not(any(target_os = "macos", target_os = "linux", target_os = "windows"))
))]
pub fn follow() {}

#[cfg(all(
    feature = "engine",
    not(any(target_os = "macos", target_os = "linux", target_os = "windows"))
))]
pub fn is_off() -> bool {
    true
}

#[cfg(all(
    feature = "engine",
    not(any(target_os = "macos", target_os = "linux", target_os = "windows"))
))]
pub fn is_following() -> bool {
    false
}

/// Registers the tunnels for SSH connections that explicitly select one.
/// For the app and `thinkterm`.
pub fn use_for_ssh() {
    if !SUPPORTED {
        return;
    }
    wezterm_ssh::set_wireguard_dialer(Some(std::sync::Arc::new(
        |tunnel: &str,
         revision,
         host: &str,
         port: u16,
         family,
         timeout,
         cancelled: &dyn Fn() -> bool| {
            dial(
                tunnel, revision, host, port, family, timeout, cancelled, false,
            )
        },
    )));
    wezterm_ssh::set_wireguard_revisions(Some(std::sync::Arc::new(revision_of)));
}

/// The tunnel `name`'s configuration as it is now (`config_revision`): what
/// a connection set up through it is pinned to.
fn revision_of(name: &str) -> Option<u64> {
    load_summary()
        .ok()?
        .into_iter()
        .find(|summary| summary.name == name)
        .map(|summary| summary.config_revision)
}

/// [`use_for_ssh`] for the mux server: through whichever process holds
/// the tunnels, once the predecessor's have gone after a takeover.
pub fn use_for_ssh_in_server() {
    if !SUPPORTED {
        return;
    }
    wezterm_ssh::set_wireguard_dialer(Some(std::sync::Arc::new(
        |tunnel: &str,
         revision,
         host: &str,
         port: u16,
         family,
         timeout,
         cancelled: &dyn Fn() -> bool| {
            dial(
                tunnel, revision, host, port, family, timeout, cancelled, true,
            )
        },
    )));
    wezterm_ssh::set_wireguard_revisions(Some(std::sync::Arc::new(revision_of)));
}

/// A connection to `host:port` through the tunnel `tunnel`, asked of the
/// process holding it. Never through anything else: a tunnel that is off,
/// or does not carry the host, is an error, as is one set up again since
/// the connection was made for its configuration `revision`. Blocks while
/// connecting, and gives up soon after `cancelled` says so.
#[allow(clippy::too_many_arguments)]
pub fn dial(
    tunnel: &str,
    revision: Option<u64>,
    host: &str,
    port: u16,
    family: wezterm_ssh::AddressFamily,
    timeout: Option<Duration>,
    cancelled: &dyn Fn() -> bool,
    in_server: bool,
) -> Result<socket2::Socket> {
    if !SUPPORTED {
        return Err(anyhow!(
            "WireGuard tunnels are not supported on this platform"
        ));
    }
    let tunnels = load_summary()?;
    let Some(summary) = tunnels.iter().find(|summary| summary.name == tunnel) else {
        return Err(anyhow!("there is no WireGuard tunnel named {tunnel}"));
    };
    // What a password was kept for goes with the configuration it was
    // checked against: another server under the same name is not it.
    if revision.is_some_and(|revision| revision != summary.config_revision) {
        return Err(anyhow!(
            "the WireGuard tunnel {tunnel} was set up again since this connection was made: \
             connect again to go through it as it is now"
        ));
    }
    if !summary.enabled {
        return Err(anyhow!(
            "the WireGuard tunnel {tunnel} is off: turn it on in Remote Hosts, or with \
             `thinkterm wireguard up {tunnel}`"
        ));
    }
    through_holder(summary, host, port, family, timeout, cancelled, in_server)
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
fn through_holder(
    summary: &Summary,
    host: &str,
    port: u16,
    family: wezterm_ssh::AddressFamily,
    timeout: Option<Duration>,
    cancelled: &dyn Fn() -> bool,
    in_server: bool,
) -> Result<socket2::Socket> {
    use thinkterm_tailnet::shared::{ask_with, wait_out_takeover, Asked};
    let timeout = timeout.unwrap_or(DIAL_TIMEOUT);
    let started = std::time::Instant::now();
    if in_server && !wait_out_takeover(timeout, cancelled) {
        return Err(anyhow!(
            "the tunnel was still being taken over from the server before"
        ));
    }
    let path = settings::socket_path()?;
    let tunnel = &summary.name;
    let mut request = DialRequest {
        tunnel: SelectedTunnel {
            name: tunnel.clone(),
            config_revision: summary.config_revision,
        },
        host: host.to_owned(),
        port,
        family: thinkterm_tailnet::shared::family(family),
        timeout_ms: 0,
    };
    // One time for all of it: waiting for a holder, and what the holder
    // does with what is left.
    let deadline = started + timeout.min(HOLDER_WAIT);
    // Whether a holder answered at all: one that took the request and
    // went without an answer has the tunnel on its way up.
    let mut reached = false;
    loop {
        let left = timeout.saturating_sub(started.elapsed());
        request.timeout_ms = u64::try_from(left.as_millis()).unwrap_or(u64::MAX);
        match ask_with(&path, &request, left, cancelled) {
            Asked::Answered(Some(dialed)) => return dialed,
            Asked::Answered(None) => {
                return Err(anyhow!("the process holding the tunnel did not answer"))
            }
            Asked::Gone => reached = true,
            Asked::Nobody => {}
        }
        if cancelled() {
            return Err(anyhow!("the session was closed while connecting"));
        }
        if std::time::Instant::now() >= deadline {
            if reached {
                return Err(anyhow!("the tunnel {tunnel} did not come up in time"));
            }
            return Err(anyhow!(
                "nothing on this machine holds the tunnels yet: they run while a mux server \
                 does (`thinkterm-mux-server --daemonize`), in its thinkterm-tailnet; one \
                 started by an older ThinkTerm holds none until it is restarted"
            ));
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn through_holder(
    _summary: &Summary,
    _host: &str,
    _port: u16,
    _family: wezterm_ssh::AddressFamily,
    _timeout: Option<Duration>,
    _cancelled: &dyn Fn() -> bool,
    _in_server: bool,
) -> Result<socket2::Socket> {
    let _ = (DIAL_TIMEOUT, HOLDER_WAIT);
    Err(anyhow!(
        "WireGuard tunnels are not supported on this platform"
    ))
}
