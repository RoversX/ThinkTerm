//! The app's side of WireGuard tunnels (see thinkterm_wireguard): Remote
//! Hosts imports them from a `.conf`, lists them with how their servers are
//! doing, turns them on and off, and a host picks one as its network. The
//! machine's mux server keeps `thinkterm-tailnet` running while one is on,
//! which holds them as it holds the tailnet's node -- started from here
//! when no server runs, as for the tailnet. Built without the `tailnet`
//! feature the page has no WireGuard group, and nothing here does anything.

/// A tunnel as the page shows it.
#[cfg_attr(not(feature = "tailnet"), allow(dead_code))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Tunnel {
    pub name: String,
    pub enabled: bool,
    /// What its server lists it by.
    pub public_key: String,
    pub addresses: Vec<String>,
    pub servers: Vec<Server>,
    pub state: State,
}

#[cfg_attr(not(feature = "tailnet"), allow(dead_code))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Server {
    pub endpoint: String,
    pub allowed_ips: Vec<String>,
    /// Where the Endpoint resolved to, while the tunnel runs.
    pub address: Option<String>,
    /// Seconds since a handshake with it last completed.
    pub handshake_ago: Option<u64>,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub problem: Option<String>,
}

#[cfg_attr(not(feature = "tailnet"), allow(dead_code))]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Off,
    /// On, and nothing holds it: no mux server runs, or not yet.
    NotRunning,
    Starting,
    /// Every server answered within a session's lifetime.
    Up,
    /// Running, its server not answering (yet).
    Waiting,
    Failed(String),
    /// Another ThinkTerm process on the machine holds the tunnels.
    HeldElsewhere,
    /// Its configuration no longer decrypts: imported again, it runs.
    Unreadable,
}

/// What an import came to, for the page to say until the next one.
#[cfg_attr(not(feature = "tailnet"), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub text: String,
    pub error: bool,
}

pub use imp::*;

#[cfg(feature = "tailnet")]
mod imp {
    use super::{Notice, Server, State, Tunnel};
    use std::path::PathBuf;
    use std::sync::{mpsc, Mutex, OnceLock};
    use std::time::{Duration, Instant};
    use thinkterm_wireguard::report::unix_now;
    use thinkterm_wireguard::{settings, Report, Summary, TunnelState};
    use window::{Window, WindowOps};

    /// How often the page reads the settings and the report again while it
    /// is on screen: both change from outside this process.
    const POLL_INTERVAL: Duration = Duration::from_secs(2);

    struct Cache {
        tunnels: Vec<Tunnel>,
        read_at: Option<Instant>,
        reading: bool,
        generation: u64,
        notice: Option<Notice>,
        /// Changes queued and not yet saved: the tunnels show them made,
        /// and are not read again over them meanwhile.
        pending: usize,
        /// Why the last switch could not be saved, until the next is.
        error: Option<String>,
    }

    static CACHE: Mutex<Cache> = Mutex::new(Cache {
        tunnels: vec![],
        read_at: None,
        reading: false,
        generation: 0,
        notice: None,
        pending: 0,
        error: None,
    });

    /// A change of the settings, saved off the main thread: the file is
    /// locked, its secrets decrypted and sealed again, and waited onto the
    /// disk.
    struct Change {
        save: Box<dyn FnOnce() -> anyhow::Result<()> + Send>,
        /// A tunnel turned on: a server to act on it, if none runs.
        turns_on: bool,
        /// A removal, whose failure is said where the panel was.
        removes: bool,
        window: Option<Window>,
    }

    /// Queues `change`, saved after those before it, in the order made.
    fn queue(change: Change, show: impl FnOnce(&mut Vec<Tunnel>)) {
        static CHANGES: OnceLock<Mutex<mpsc::Sender<Change>>> = OnceLock::new();
        let changes = CHANGES.get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Change>();
            let spawned = std::thread::Builder::new()
                .name("wireguard-settings".into())
                .spawn(move || {
                    for change in rx {
                        save(change);
                    }
                });
            if let Err(err) = spawned {
                log::warn!("wireguard: {err}");
            }
            Mutex::new(tx)
        });
        {
            let mut cache = CACHE.lock().unwrap();
            cache.pending += 1;
            cache.generation += 1;
            show(&mut cache.tunnels);
        }
        if let Err(mpsc::SendError(change)) = changes.lock().unwrap().send(change) {
            // No thread to save it on: saved here, as it is.
            save(change);
        }
    }

    fn save(change: Change) {
        let saved = (change.save)().map_err(|err| format!("{err:#}"));
        if saved.is_ok() && change.turns_on {
            crate::tailnet::ensure_server();
        }
        let generation = CACHE.lock().unwrap().generation;
        let tunnels = read();
        {
            let mut cache = CACHE.lock().unwrap();
            cache.pending = cache.pending.saturating_sub(1);
            match saved {
                Ok(()) => cache.error = None,
                Err(error) if change.removes => {
                    cache.notice = Some(Notice {
                        text: crate::i18n::tr_args(
                            "ssh-wireguard-save-error",
                            &args(&[("error", error)]),
                        ),
                        error: true,
                    })
                }
                Err(error) => cache.error = Some(error),
            }
            // Read once the last queued change is in, not over those still
            // to come.
            if cache.pending == 0 && cache.generation == generation {
                cache.tunnels = tunnels;
                cache.read_at = Some(Instant::now());
            }
        }
        if let Some(window) = change.window {
            window.invalidate();
        }
    }

    pub fn available() -> bool {
        thinkterm_wireguard::SUPPORTED
    }

    /// Paint the cached snapshot while the next one is being read.
    pub fn tunnels(window: Option<&Window>) -> Vec<Tunnel> {
        let mut cache = CACHE.lock().unwrap();
        let snapshot = cache.tunnels.clone();
        if cache.reading
            || cache.pending != 0
            || cache.read_at.is_some_and(|at| at.elapsed() < POLL_INTERVAL)
        {
            return snapshot;
        }
        let Some(window) = window.cloned() else {
            return snapshot;
        };
        cache.reading = true;
        let generation = cache.generation;
        drop(cache);
        promise::spawn::spawn(async move {
            let tunnels = smol::unblock(read).await;
            {
                let mut cache = CACHE.lock().unwrap();
                cache.reading = false;
                if cache.generation == generation {
                    cache.tunnels = tunnels;
                    cache.read_at = Some(Instant::now());
                }
            }
            window.invalidate();
        })
        .detach();
        snapshot
    }

    fn read() -> Vec<Tunnel> {
        let Ok(summaries) = thinkterm_wireguard::load_summary() else {
            return vec![];
        };
        let report = thinkterm_wireguard::read_live_report();
        summaries
            .iter()
            .map(|summary| tunnel(summary, report.as_ref()))
            .collect()
    }

    fn tunnel(summary: &Summary, report: Option<&Report>) -> Tunnel {
        let running = report.and_then(|report| report.for_summary(summary));
        let now = unix_now();
        let peers = running
            .map(|tunnel| tunnel.peers.clone())
            .unwrap_or_default();
        let servers: Vec<Server> = summary
            .peers
            .iter()
            .enumerate()
            .map(|(index, peer)| {
                let seen = peers.get(index);
                Server {
                    endpoint: peer.endpoint.clone(),
                    allowed_ips: peer.allowed_ips.clone(),
                    address: seen.and_then(|seen| seen.address.clone()),
                    handshake_ago: seen
                        .and_then(|seen| seen.last_handshake)
                        .map(|at| now.saturating_sub(at)),
                    rx_bytes: seen.map_or(0, |seen| seen.rx_bytes),
                    tx_bytes: seen.map_or(0, |seen| seen.tx_bytes),
                    problem: seen.and_then(|seen| seen.problem.clone()),
                }
            })
            .collect();
        let state = if summary.unreadable {
            State::Unreadable
        } else if !summary.enabled {
            State::Off
        } else {
            match running.map(|tunnel| &tunnel.state) {
                None => State::NotRunning,
                Some(TunnelState::Starting) => State::Starting,
                Some(TunnelState::Failed { error }) => State::Failed(error.clone()),
                Some(TunnelState::HeldElsewhere) => State::HeldElsewhere,
                Some(TunnelState::Running) => {
                    let answered = !peers.is_empty()
                        && peers.len() == servers.len()
                        && peers.iter().all(|peer| peer.answered());
                    if answered {
                        State::Up
                    } else {
                        State::Waiting
                    }
                }
            }
        };
        Tunnel {
            name: summary.name.clone(),
            enabled: summary.enabled,
            public_key: summary.public_key.clone(),
            addresses: summary.addresses.clone(),
            servers,
            state,
        }
    }

    /// What the last import said, until the next one or `dismiss_notice`.
    pub fn notice() -> Option<Notice> {
        CACHE.lock().unwrap().notice.clone()
    }

    pub fn dismiss_notice() {
        CACHE.lock().unwrap().notice = None;
    }

    /// Keeps the configuration in `path` as a new tunnel, on, named after
    /// the file (another name of it if that one is taken); off the main
    /// thread, `window` repainted with what it came to.
    pub fn import(path: PathBuf, window: Option<Window>) {
        let spawned = std::thread::Builder::new()
            .name("wireguard-import".into())
            .spawn(move || {
                let notice = match import_now(&path) {
                    Ok(text) => Notice { text, error: false },
                    Err(err) => Notice {
                        text: crate::i18n::tr_args(
                            "ssh-wireguard-import-failed",
                            &args(&[("error", format!("{err:#}"))]),
                        ),
                        error: true,
                    },
                };
                {
                    let mut cache = CACHE.lock().unwrap();
                    cache.generation += 1;
                    cache.read_at = None;
                    cache.notice = Some(notice);
                }
                if let Some(window) = window {
                    window.invalidate();
                }
            });
        if let Err(err) = spawned {
            log::warn!("wireguard: {err}");
        }
    }

    fn import_now(path: &PathBuf) -> anyhow::Result<String> {
        let text = std::fs::read_to_string(path)?;
        let base = settings::name_from_file(path);
        let taken: Vec<String> = thinkterm_wireguard::load_summary()?
            .into_iter()
            .map(|tunnel| tunnel.name)
            .collect();
        let mut name = base.clone();
        let mut n = 2;
        // Names that differ only in case are one name (see `settings::put`).
        while taken.iter().any(|taken| taken.eq_ignore_ascii_case(&name)) {
            let suffix = format!("-{n}");
            let room = 32usize.saturating_sub(suffix.len());
            name = format!("{}{suffix}", &base[..base.len().min(room)]);
            n += 1;
        }
        let imported = settings::import(&name, &text, true, false)?;
        crate::tailnet::ensure_server();
        let mut text =
            crate::i18n::tr_args("ssh-wireguard-imported", &args(&[("name", name.clone())]));
        for ignored in &imported.ignored {
            text.push('\n');
            text.push_str(&crate::i18n::tr_args(
                ignored_id(ignored.kind),
                &args(&[("key", ignored.key.to_string())]),
            ));
        }
        Ok(text)
    }

    fn ignored_id(kind: thinkterm_wireguard::config::IgnoredKind) -> &'static str {
        use thinkterm_wireguard::config::IgnoredKind;
        match kind {
            IgnoredKind::Dns => "ssh-wireguard-ignored-dns",
            IgnoredKind::ListenPort => "ssh-wireguard-ignored-listen-port",
            IgnoredKind::Routes => "ssh-wireguard-ignored-routes",
            IgnoredKind::Script => "ssh-wireguard-ignored-script",
            IgnoredKind::SaveConfig => "ssh-wireguard-ignored-save-config",
            IgnoredKind::ExtraAddresses => "ssh-wireguard-ignored-extra-addresses",
        }
    }

    /// Turns the tunnel `name` on or off: shown so at once, saved off the
    /// main thread, `window` repainted once it is. Why it could not be is
    /// in [`change_error`].
    pub fn set_enabled(name: &str, on: bool, window: Option<Window>) {
        let to_save = name.to_owned();
        queue(
            Change {
                save: Box::new(move || settings::set_enabled(&to_save, on)),
                turns_on: on,
                removes: false,
                window,
            },
            |tunnels| {
                if let Some(tunnel) = tunnels.iter_mut().find(|tunnel| tunnel.name == name) {
                    tunnel.enabled = on;
                    tunnel.state = if on { State::Starting } else { State::Off };
                }
            },
        );
    }

    /// Forgets the tunnel `name`: gone from the page at once, saved off the
    /// main thread. Why it could not be is the page's notice.
    pub fn remove(name: &str, window: Option<Window>) {
        let to_remove = name.to_owned();
        queue(
            Change {
                save: Box::new(move || settings::remove(&to_remove)),
                turns_on: false,
                removes: true,
                window,
            },
            |tunnels| tunnels.retain(|tunnel| tunnel.name != name),
        );
    }

    /// Why the last switch could not be saved.
    pub fn change_error() -> Option<String> {
        CACHE.lock().unwrap().error.clone()
    }

    pub fn clear_change_error() {
        CACHE.lock().unwrap().error = None;
    }

    fn args(named: &[(&str, String)]) -> fluent_bundle::FluentArgs<'static> {
        let mut args = fluent_bundle::FluentArgs::new();
        for (key, value) in named {
            args.set(key.to_string(), value.clone());
        }
        args
    }
}

#[cfg(not(feature = "tailnet"))]
mod imp {
    use super::{Notice, Tunnel};
    use std::path::PathBuf;
    use window::Window;

    pub fn available() -> bool {
        false
    }

    pub fn tunnels(_window: Option<&Window>) -> Vec<Tunnel> {
        vec![]
    }

    pub fn notice() -> Option<Notice> {
        None
    }

    pub fn dismiss_notice() {}

    pub fn import(_path: PathBuf, _window: Option<Window>) {}

    pub fn set_enabled(_name: &str, _on: bool, _window: Option<Window>) {}

    pub fn remove(_name: &str, _window: Option<Window>) {}

    pub fn change_error() -> Option<String> {
        None
    }

    pub fn clear_change_error() {}
}
