//! What the tunnels are doing, as the process holding them --
//! `thinkterm-tailnet` -- last saw. It writes that to a file in the runtime
//! folder, which is how the app and `thinkterm wireguard` learn it without
//! asking.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The status file's contents.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// The process that wrote it.
    pub pid: u32,
    /// The settings' revision it last acted on.
    pub revision: u64,
    /// Every tunnel that is on, as far as the process got with it.
    pub tunnels: Vec<TunnelReport>,
}

impl Report {
    pub fn tunnel(&self, name: &str) -> Option<&TunnelReport> {
        self.tunnels.iter().find(|tunnel| tunnel.name == name)
    }

    /// Status for exactly the configuration the caller is displaying:
    /// still the one it runs on, whatever switches came since.
    pub fn for_summary(&self, summary: &crate::Summary) -> Option<&TunnelReport> {
        self.tunnel(&summary.name)
            .filter(|tunnel| tunnel.config_revision == summary.config_revision)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelReport {
    pub name: String,
    /// The switch of the tunnel acted on: `up` waits for its own.
    #[serde(default)]
    pub revision: u64,
    /// The import of the configuration it runs on (see
    /// [`crate::settings::Tunnel::config_revision`]).
    #[serde(default)]
    pub config_revision: u64,
    pub state: TunnelState,
    pub peers: Vec<PeerReport>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum TunnelState {
    /// On, not running yet.
    #[default]
    Starting,
    /// Running: whether its servers answer is in its peers.
    Running,
    /// It could not start: why.
    Failed { error: String },
    /// Another ThinkTerm process on the machine holds the tunnels.
    HeldElsewhere,
}

/// How one server of a tunnel is doing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerReport {
    /// The server's key, as the configuration names it.
    pub public_key: String,
    /// Its Endpoint as written.
    pub endpoint: String,
    /// Where the Endpoint resolved to, once it has.
    #[serde(default)]
    pub address: Option<String>,
    /// When a handshake with it last completed, in seconds since 1970.
    #[serde(default)]
    pub last_handshake: Option<u64>,
    /// A session has been confirmed since the last explicit reset.
    #[serde(default)]
    pub ready: bool,
    /// What came from it and went to it on the underlay, in bytes.
    #[serde(default)]
    pub rx_bytes: u64,
    #[serde(default)]
    pub tx_bytes: u64,
    /// Why it cannot be reached, as far as the tunnel can tell: its name
    /// did not resolve.
    #[serde(default)]
    pub problem: Option<String>,
}

/// How long a session lasts without a new handshake: a handshake older
/// than this says nothing about whether the server is there now.
pub const SESSION_LIFETIME_SECS: u64 = 180;

impl PeerReport {
    /// Whether the server has answered since startup or recovery. A tunnel
    /// left idle has no session after SESSION_LIFETIME_SECS, which says
    /// nothing against its server: its next packet makes a new one.
    pub fn answered(&self) -> bool {
        self.ready
    }
}

pub(crate) fn report_path() -> PathBuf {
    ::config::RUNTIME_DIR.join(::config::runtime_file_name("wireguard-status.json"))
}

/// The last report, whoever wrote it.
pub(crate) fn read_report() -> Option<Report> {
    let text = std::fs::read_to_string(report_path()).ok()?;
    serde_json::from_str(&text).ok()
}

/// The last report, if the process that wrote it still runs: one left
/// behind by a process since gone describes nothing.
pub fn read_live_report() -> Option<Report> {
    read_report().filter(|report| {
        thinkterm_tailnet::shared::process_is_running(report.pid)
            && (!report
                .tunnels
                .iter()
                .any(|tunnel| tunnel.state == TunnelState::Running)
                || crate::settings::socket_path()
                    .is_ok_and(|path| thinkterm_tailnet::shared::socket_answers(&path)))
    })
}

/// Not waited onto the disk: it is rewritten as the tunnels change, and
/// means nothing after a restart.
#[cfg(feature = "engine")]
pub(crate) fn write_report(report: &Report) {
    let result = serde_json::to_vec_pretty(report)
        .map_err(anyhow::Error::from)
        .and_then(|bytes| thinkterm_tailnet::shared::write_private(&report_path(), &bytes, false));
    if let Err(err) = result {
        log::warn!("wireguard: writing the status file: {err:#}");
    }
}

/// Seconds since 1970, as the reports keep times.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}
