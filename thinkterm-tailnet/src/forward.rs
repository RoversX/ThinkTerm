//! Saved loopback TCP forwards. The GUI and CLI change the same settings
//! under the settings lock. Only the process holding the node opens sockets.

use crate::{Peer, Report, Settings, Status};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const MAX_RULES: usize = 16;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Forwards {
    pub restore: bool,
    pub rules: BTreeMap<u16, Forward>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Forward {
    pub host: String,
    pub port: u16,
    pub peer_id: String,
    pub membership: String,
    pub control_url: Option<String>,
    // Which run of the background server enabled it. None means stopped.
    pub session: Option<String>,
    #[serde(default)]
    pub activation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bind_error: Option<String>,
}

impl Forward {
    pub fn destination(&self) -> String {
        match self.host.parse::<std::net::Ipv6Addr>() {
            Ok(ip) => format!("[{ip}]:{}", self.port),
            Err(_) => format!("{}:{}", self.host, self.port),
        }
    }

    pub fn enabled(&self, restore: bool, session: Option<&str>) -> bool {
        self.session
            .as_deref()
            .is_some_and(|id| restore || Some(id) == session)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ForwardStatus {
    Listening,
    Waiting,
    Failed(String),
}

pub enum ForwardChange {
    Add {
        local: u16,
        host: String,
        port: u16,
        selected: Option<(String, String, Option<String>)>,
    },
    Start(u16),
    Stop(u16),
    Remove(u16),
    Restore(bool),
}

impl ForwardChange {
    /// Saves the change and, for a start or stop, waits for the listener to
    /// say how it went: what the CLI does.
    pub fn save(self) -> Result<Settings> {
        self.save_and(true)
    }

    /// Saves the change without waiting for the listener: what a page that
    /// shows each rule's state does, so that its other changes, saved one
    /// after another, do not wait behind a listener.
    pub fn save_only(self) -> Result<Settings> {
        self.save_and(false)
    }

    fn save_and(self, wait_for_it: bool) -> Result<Settings> {
        let wait = match &self {
            Self::Add { local, .. } | Self::Start(local) => Some((*local, true)),
            Self::Stop(local) | Self::Remove(local) => Some((*local, false)),
            Self::Restore(_) => None,
        };
        let mut report = crate::read_live_report();
        if matches!(wait, Some((_, true))) {
            let revision = crate::load_summary()?.revision;
            let until = std::time::Instant::now() + std::time::Duration::from_secs(4);
            while report.as_ref().is_some_and(|r| r.revision < revision)
                && std::time::Instant::now() < until
            {
                std::thread::sleep(std::time::Duration::from_millis(150));
                report = crate::read_live_report();
            }
        }
        let mut error = None;
        let changed = crate::update_if(|settings| {
            error = self.apply(settings, report.as_ref()).err();
            error.is_none()
        })?;
        if let Some(err) = error {
            return Err(err);
        }
        let saved = changed.context("the forwarding settings could not be saved")?;
        if let Some((port, start)) = wait.filter(|_| wait_for_it) {
            wait_for_listener(&saved, port, start)?;
        }
        Ok(saved)
    }

    fn apply(self, settings: &mut Settings, report: Option<&Report>) -> Result<()> {
        let session = report.and_then(|r| r.forward_session.as_deref());
        let connected = || -> Result<(&Report, &str, &str)> {
            let report = report
                .filter(|r| {
                    settings.enabled
                        && r.revision == settings.revision
                        && matches!(r.status, Status::Connected { .. })
                })
                .context("wait for the tailnet to connect and apply its settings")?;
            Ok((
                report,
                report
                    .membership
                    .as_deref()
                    .context("missing tailnet identity")?,
                session.context("restart the background server to enable local forwarding")?,
            ))
        };
        let forwards = &mut settings.forwards;
        match self {
            Self::Add {
                local,
                host,
                port,
                selected,
            } => {
                ensure!(
                    local >= 1024 && port != 0,
                    "use a local port from 1024 to 65535 and a nonzero target port"
                );
                ensure!(
                    !forwards.rules.contains_key(&local),
                    "local port {local} already has a rule"
                );
                ensure!(
                    forwards.rules.len() < MAX_RULES,
                    "at most {MAX_RULES} forwarding rules can be saved"
                );
                let (report, membership, session) = connected()?;
                let mut peers = report.peers.iter().filter(|p| p.answers_to(host.trim()));
                let peer = peers
                    .next()
                    .context("target is not a device on this tailnet")?;
                ensure!(
                    peers.next().is_none(),
                    "more than one device matches; use its full name or tailnet IP"
                );
                if let Some((id, network, control)) = selected {
                    ensure!(
                        peer.stable_id == id
                            && network == membership
                            && crate::same_control_server(&control, &settings.control_url),
                        "the selected device changed; select it again"
                    );
                }
                ensure!(
                    !peer.stable_id.is_empty() && peer.address().is_some(),
                    "target device has no usable identity or address"
                );
                forwards.rules.insert(
                    local,
                    Forward {
                        host: if peer.fqdn.is_empty() {
                            host.trim().into()
                        } else {
                            peer.fqdn.clone()
                        },
                        port,
                        peer_id: peer.stable_id.clone(),
                        membership: membership.into(),
                        control_url: settings.control_url.clone(),
                        session: Some(session.into()),
                        activation: settings.revision.wrapping_add(1),
                        bind_error: None,
                    },
                );
            }
            Self::Start(local) => {
                let (report, membership, session) = connected()?;
                let rule = forwards
                    .rules
                    .get_mut(&local)
                    .context("no rule for this local port")?;
                ensure!(
                    crate::same_control_server(&rule.control_url, &settings.control_url)
                        && rule.membership == membership
                        && target(&report.peers, &rule.peer_id).is_some(),
                    "this rule belongs to another network or device"
                );
                rule.session = Some(session.into());
                rule.activation = settings.revision.wrapping_add(1);
                rule.bind_error = None;
            }
            Self::Stop(local) => {
                let rule = forwards
                    .rules
                    .get_mut(&local)
                    .context("no rule for this local port")?;
                rule.session = None;
                rule.bind_error = None;
            }
            Self::Remove(local) => {
                if forwards.rules.remove(&local).is_none() {
                    bail!("no rule for local port {local}");
                }
            }
            Self::Restore(on) => {
                if on != forwards.restore {
                    for rule in forwards.rules.values_mut() {
                        // A change of preference preserves the current enabled set.
                        if rule.enabled(forwards.restore, session) {
                            rule.session = session.map(str::to_owned);
                        } else {
                            rule.session = None;
                        }
                    }
                    forwards.restore = on;
                }
            }
        }
        Ok(())
    }
}

/// A saved enable/disable is complete when the listener shares its outcome.
fn wait_for_listener(saved: &Settings, port: u16, start: bool) -> Result<()> {
    use std::time::{Duration, Instant};
    let until = Instant::now() + Duration::from_secs(12);
    loop {
        match crate::read_live_report() {
            None if !start
                && !crate::status::read_report().is_some_and(|r| {
                    r.local_forwards.contains_key(&port) && crate::status::process_is_running(r.pid)
                }) =>
            {
                return Ok(())
            }
            Some(report) if report.revision >= saved.revision => {
                if report.revision != saved.revision {
                    let current = crate::load_summary()?.forwards.rules.remove(&port);
                    if start {
                        if let Some(rule) = current.as_ref().filter(|r| {
                            saved
                                .forwards
                                .rules
                                .get(&port)
                                .is_some_and(|requested| requested.activation == r.activation)
                        }) {
                            if let Some(error) = &rule.bind_error {
                                bail!("rule saved and stopped; listening on 127.0.0.1:{port} failed: {error}");
                            }
                        }
                    }
                    ensure!(
                        current.as_ref() == saved.forwards.rules.get(&port),
                        "another change superseded the rule for port {port}"
                    );
                }
                match (report.local_forwards.get(&port), start) {
                    (Some(ForwardStatus::Listening), true) | (None, false) => return Ok(()),
                    (Some(ForwardStatus::Failed(error)), true) => {
                        bail!("rule saved; listening on 127.0.0.1:{port} failed: {error}")
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        if Instant::now() >= until {
            bail!("rule saved; the background server has not confirmed the change");
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

pub(crate) fn target<'a>(peers: &'a [Peer], id: &str) -> Option<&'a Peer> {
    if id.is_empty() {
        return None;
    }
    let mut matching = peers.iter().filter(|p| p.stable_id == id);
    let peer = matching.next()?;
    (matching.next().is_none() && peer.address().is_some()).then_some(peer)
}

#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
pub(crate) fn process_session() -> &'static str {
    static SESSION: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SESSION.get_or_init(|| {
        format!(
            "{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connected() -> (Settings, Report) {
        let settings = Settings {
            enabled: true,
            ..Default::default()
        };
        let report = Report {
            status: Status::Connected {
                name: "laptop".into(),
                address: None,
            },
            membership: Some("my-tailnet/laptop".into()),
            forward_session: Some("server-a".into()),
            peers: vec![Peer {
                stable_id: "device-a".into(),
                name: "model".into(),
                ipv4: Some("100.64.0.2".parse().unwrap()),
                ..Default::default()
            }],
            ..Default::default()
        };
        (settings, report)
    }

    fn add(settings: &mut Settings, report: &Report, local: u16) -> Result<()> {
        ForwardChange::Add {
            local,
            port: 8000,
            host: "model".into(),
            selected: None,
        }
        .apply(settings, Some(report))
    }

    #[test]
    fn cold_start_and_restore_keep_only_enabled_rules() {
        let (mut s, mut r) = connected();
        add(&mut s, &r, 18000).unwrap();
        add(&mut s, &r, 18001).unwrap();
        ForwardChange::Stop(18001).apply(&mut s, Some(&r)).unwrap();
        let active = |s: &Settings, r: &Report, local| {
            s.forwards.rules[&local].enabled(s.forwards.restore, r.forward_session.as_deref())
        };
        assert!(active(&s, &r, 18000));
        r.forward_session = Some("server-b".into());
        assert!(!active(&s, &r, 18000));
        ForwardChange::Restore(true)
            .apply(&mut s, Some(&r))
            .unwrap();
        assert!(!active(&s, &r, 18000));
        ForwardChange::Start(18000).apply(&mut s, Some(&r)).unwrap();
        r.forward_session = Some("server-c".into());
        assert!(active(&s, &r, 18000));
        assert!(!active(&s, &r, 18001));
        ForwardChange::Restore(false)
            .apply(&mut s, Some(&r))
            .unwrap();
        assert!(active(&s, &r, 18000));
        let old = s.clone();
        s.enabled = false;
        s.close_ports_unless_same_tailnet(&old);
        assert!(!active(&s, &r, 18000));
        assert_eq!(s.forwards.rules.len(), 2);
    }

    #[test]
    fn selecting_a_device_checks_identity_revision_and_port() {
        let (mut s, mut r) = connected();
        add(&mut s, &r, 18000).unwrap();
        assert!(add(&mut s, &r, 18000).is_err());
        assert!(add(&mut s, &r, 0).is_err());
        r.peers[0].stable_id = "replacement".into();
        assert!(ForwardChange::Start(18000).apply(&mut s, Some(&r)).is_err());
        r.revision += 1;
        assert!(add(&mut s, &r, 18001).is_err());
        ForwardChange::Remove(18000).apply(&mut s, None).unwrap();
        assert!(s.forwards.rules.is_empty());
    }
}
