//! Soul's existing loopback WebSocket service. The pane supplies the instance,
//! and the gateway itself resolves the live TUI connection for that mux/pane.
pub use crate::process::Target;
use crate::process::{listening_ports, pane_procs};
use crate::ws;
use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    fs, io,
    net::{Ipv4Addr, Shutdown, SocketAddr, TcpStream},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{mpsc, Arc, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Endpoint {
    home: PathBuf,
    port: u16,
}

impl Endpoint {
    /// A gateway that is nowhere, for what is tested without one.
    #[cfg(test)]
    pub(super) fn nowhere() -> Self {
        Self {
            home: PathBuf::new(),
            port: 0,
        }
    }

    pub fn of(target: &Target) -> Result<Self> {
        ensure!(target.mux_socket.is_some(), "missing mux identity");
        let mut endpoint = None;
        for p in pane_procs(target, &["soul"]) {
            if p.argv.iter().skip(1).any(|arg| arg == "gateway") {
                continue;
            }
            let home = match p.var("SOUL_HOME").filter(|s| !s.is_empty()) {
                Some(path) => PathBuf::from(path),
                None => {
                    PathBuf::from(p.var("HOME").context("Soul process has no home")?).join(".soul")
                }
            };
            ensure!(home.is_absolute(), "Soul home must be absolute");
            let port = p
                .var("SOUL_GATEWAY_PORT")
                .and_then(|s| s.parse().ok())
                .filter(|n| *n != 0)
                .unwrap_or(9300);
            let found = Endpoint { home, port };
            ensure!(
                endpoint.as_ref().is_none_or(|e| *e == found),
                "multiple Soul instances in pane (including PID {})",
                p.pid
            );
            endpoint = Some(found);
        }
        endpoint.context("no live Soul TUI in this pane")
    }
}

pub(super) enum Input {
    Frame(Value),
    Disconnected(String),
    #[cfg(feature = "host")]
    Operation(String),
    #[cfg(feature = "host")]
    Eof,
}

pub(super) struct Gateway {
    stream: TcpStream,
    writer: Arc<Mutex<ws::Writer<TcpStream>>>,
    #[cfg(feature = "host")]
    pub tx: mpsc::Sender<Input>,
    rx: mpsc::Receiver<Input>,
    deferred: VecDeque<Input>,
    next_id: u64,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

const WAIT: Duration = Duration::from_secs(8);

impl Gateway {
    pub(super) fn connect(endpoint: &Endpoint) -> Result<Self> {
        let run = endpoint.home.join("run");
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, endpoint.port));
        let stream = TcpStream::connect_timeout(&addr, WAIT)?;
        // Check the listener after connecting and before handing it the token.
        let pid: u32 = fs::read_to_string(run.join("gateway.pid"))?
            .trim()
            .parse()?;
        ensure!(
            pid > 1
                && listening_ports(pid).contains(&endpoint.port)
                && holds_lock(pid, &run.join("gateway.lock")),
            "could not verify the Soul gateway for this home"
        );
        let path = run.join("gateway.token");
        let meta = path.symlink_metadata()?;
        ensure!(
            meta.is_file()
                && meta.uid() == unsafe { libc::getuid() }
                && meta.permissions().mode() & 0o077 == 0
                && meta.len() <= 4096,
            "invalid Soul gateway token file"
        );
        let token = fs::read_to_string(path)?;
        let (mut reader, writer) = ws::tcp(stream.try_clone()?)?;
        let (tx, rx) = mpsc::channel();
        let writer = Arc::new(Mutex::new(writer));
        {
            let tx = tx.clone();
            let writer = writer.clone();
            std::thread::spawn(move || {
                let result = (|| -> Result<()> {
                    loop {
                        match reader.next()? {
                            ws::Message::Text(raw) => {
                                if tx.send(Input::Frame(serde_json::from_str(&raw)?)).is_err() {
                                    return Ok(());
                                }
                            }
                            ws::Message::Ping(payload) => writer.lock().unwrap().pong(&payload)?,
                            ws::Message::Close => bail!("gateway closed"),
                        }
                    }
                })();
                if let Err(err) = result {
                    let _ = tx.send(Input::Disconnected(err.to_string()));
                }
            });
        }
        let mut result = Self {
            stream,
            writer,
            #[cfg(feature = "host")]
            tx,
            rx,
            deferred: VecDeque::new(),
            next_id: 0,
        };
        ensure!(
            matches!(result.rx.recv_timeout(WAIT)?,Input::Frame(v) if v["event"]=="connect.challenge"),
            "expected Soul gateway challenge"
        );
        let hello = result.call("connect", json!({
            "min_protocol":1,"max_protocol":1,
            "client":{"id":"thinkterm","version":env!("CARGO_PKG_VERSION"),"platform":std::env::consts::OS,"mode":"terminal"},
            "auth":{"token":token.trim()}
        }))?;
        ensure!(
            hello["features"]["methods"]
                .as_array()
                .is_some_and(|a| a.iter().any(|m| m == "terminal.claim")),
            "this Soul gateway does not support native terminal chat"
        );
        Ok(result)
    }

    pub(super) fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let frame = match self.exchange(method, params) {
            Ok(frame) => frame,
            Err(_) if method == "terminal.action" => return Ok(json!({"unconfirmed":true})),
            Err(error) => return Err(error),
        };
        ensure!(
            frame["ok"] == true,
            "{}",
            frame["error"]["message"]
                .as_str()
                .unwrap_or("Soul request failed")
        );
        Ok(frame["payload"].clone())
    }

    fn exchange(&mut self, method: &str, params: Value) -> Result<Value> {
        self.next_id += 1;
        let id = self.next_id.to_string();
        let req = json!({"type":"req","id":id,"method":method,"params":params});
        self.writer.lock().unwrap().text(&req.to_string())?;
        let deadline = Instant::now() + WAIT;
        loop {
            match self
                .rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))?
            {
                Input::Frame(frame) if frame["type"] == "res" && frame["id"] == id => {
                    return Ok(frame);
                }
                Input::Disconnected(err) => {
                    self.deferred.push_back(Input::Disconnected(err.clone()));
                    bail!("{err}")
                }
                input => self.deferred.push_back(input),
            }
        }
    }

    pub(super) fn next(&mut self, timeout: Duration) -> Result<Option<Input>> {
        if let Some(input) = self.deferred.pop_front() {
            return Ok(Some(input));
        }
        match self.rx.recv_timeout(timeout) {
            Ok(input) => Ok(Some(input)),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(_) => Err(anyhow!("Soul gateway disconnected")),
        }
    }

    pub(super) fn watch(&mut self, mux: &str, pane: Option<u64>) -> Result<Vec<PaneState>> {
        let result = self.call("terminal.watch", json!({"mux_socket":mux,"pane":pane}))?;
        Ok(serde_json::from_value(result["panes"].clone())?)
    }
}

#[cfg(target_os = "linux")]
fn holds_lock(pid: u32, lock: &Path) -> bool {
    let Ok(lock) = lock.canonicalize() else {
        return false;
    };
    fs::read_dir(format!("/proc/{pid}/fd")).is_ok_and(|fds| {
        fds.flatten()
            .any(|fd| fs::read_link(fd.path()).is_ok_and(|p| p == lock))
    })
}
#[cfg(target_os = "macos")]
fn holds_lock(pid: u32, lock: &Path) -> bool {
    std::process::Command::new("/usr/sbin/lsof")
        .args(["-w", "-a", "-p", &pid.to_string()])
        .arg(lock)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn holds_lock(_: u32, _: &Path) -> bool {
    false
}

#[cfg(feature = "host")]
#[derive(Clone, Default, Deserialize)]
pub(super) struct StreamSnapshot {
    pub seq: u64,
    pub text: String,
    pub reasoning: String,
}

#[derive(Clone, Deserialize)]
pub struct PaneState {
    pub pane: u64,
    pub session_key: String,
    pub binding: String,
    pub active_run: Option<String>,
    #[cfg(feature = "host")]
    pub(super) stream: Option<StreamSnapshot>,
    pub blocked: bool,
    #[serde(default)]
    pub failed: bool,
    #[cfg(feature = "host")]
    #[serde(default)]
    pub(super) asks: Vec<Value>,
}

impl PaneState {
    pub fn state(&self) -> crate::AgentState {
        if self.blocked {
            crate::AgentState::Blocked
        } else if self.active_run.is_some() {
            crate::AgentState::Working
        } else {
            crate::AgentState::Idle
        }
    }
}

pub fn mux_name(target: &Target) -> io::Result<String> {
    let path = target
        .mux_socket
        .as_ref()
        .ok_or_else(|| io::Error::other("missing mux socket"))?;
    Ok(fs::canonicalize(path)?.to_string_lossy().into_owned())
}

/// One status-only connection covers all panes of this mux on this gateway.
/// The caller decides when there are no interested panes left.
pub fn watch_status(
    endpoint: &Endpoint,
    mux: &str,
    mut update: impl FnMut(Vec<PaneState>),
    keep: impl Fn() -> bool,
) -> Result<()> {
    let mut gw = Gateway::connect(endpoint)?;
    update(gw.watch(mux, None)?);
    while keep() {
        match gw.next(Duration::from_secs(2))? {
            Some(Input::Frame(v)) if v["event"] == "terminal.changed" => {
                update(gw.watch(mux, None)?)
            }
            Some(Input::Disconnected(e)) => bail!("{e}"),
            _ => {}
        }
    }
    Ok(())
}
