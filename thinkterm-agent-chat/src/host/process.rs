//! Identify the processes and local services belonging to a mux pane.
use std::path::PathBuf;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod macos;

/// The pane the client asked about, as the mux that owns it sees it.
#[derive(Clone, Debug, Default)]
pub struct Target {
    pub pane: u64,
    /// The agent the mux found in it: `codex`, `pi`.
    pub agent: String,
    /// The pane's working directory, where the agent was started.
    pub cwd: Option<PathBuf>,
    /// The mux the pane belongs to, as its `WEZTERM_UNIX_SOCKET` names it.
    pub mux_socket: Option<String>,
}

/// A process of the pane's, as `/proc` tells it (Linux), or the kernel
/// (macOS).
#[derive(Clone, Debug, Default)]
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
pub(crate) struct PaneProc {
    pub pid: u32,
    pub argv: Vec<String>,
    environ: Vec<u8>,
}

impl PaneProc {
    /// One of its environment variables.
    pub fn var(&self, name: &str) -> Option<String> {
        let want = format!("{name}=");
        self.environ
            .split(|&b| b == 0)
            .find_map(|v| v.strip_prefix(want.as_bytes()))
            .map(|v| String::from_utf8_lossy(v).into_owned())
    }

    /// Its parent's pid.
    #[cfg(all(feature = "host", target_os = "macos"))]
    pub fn parent(&self) -> Option<u32> {
        macos::parent(self.pid)
    }

    /// Its parent's pid.
    #[cfg(all(feature = "host", not(target_os = "macos")))]
    pub fn parent(&self) -> Option<u32> {
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", self.pid)).ok()?;
        // After the name, which is in parentheses and may hold anything.
        let rest = &stat[stat.rfind(')')? + 1..];
        rest.split_whitespace().nth(1)?.parse().ok()
    }
}

/// The user's processes named one of `programs` that run in the target's
/// pane (they say so in `WEZTERM_PANE`, and in `WEZTERM_UNIX_SOCKET`
/// which mux the pane is of), where that can be read (Linux).
#[cfg(target_os = "linux")]
pub(crate) fn pane_procs(target: &Target, programs: &[&str]) -> Vec<PaneProc> {
    use std::os::unix::fs::MetadataExt;
    let me = unsafe { libc::getuid() };
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return found;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        let dir = entry.path();
        // Only the user's own processes are looked at.
        if std::fs::metadata(&dir).map_or(true, |meta| meta.uid() != me) {
            continue;
        }
        let Ok(comm) = std::fs::read_to_string(dir.join("comm")) else {
            continue;
        };
        if !programs.contains(&comm.trim()) {
            continue;
        }
        let Ok(environ) = std::fs::read(dir.join("environ")) else {
            continue;
        };
        let proc = PaneProc {
            pid,
            argv: std::fs::read(dir.join("cmdline"))
                .map(|cmdline| {
                    cmdline
                        .split(|&b| b == 0)
                        .filter(|arg| !arg.is_empty())
                        .map(|arg| String::from_utf8_lossy(arg).into_owned())
                        .collect()
                })
                .unwrap_or_default(),
            environ,
        };
        if of_pane(&proc, target) {
            found.push(proc);
        }
    }
    found
}

/// The user's processes named one of `programs` that run in the target's
/// pane, as on Linux.
#[cfg(target_os = "macos")]
pub(crate) fn pane_procs(target: &Target, programs: &[&str]) -> Vec<PaneProc> {
    procs_from(macos::named(programs), target)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(crate) fn pane_procs(_target: &Target, _programs: &[&str]) -> Vec<PaneProc> {
    Vec::new()
}

/// Whether a process runs in the target's pane, as its environment says.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn of_pane(proc: &PaneProc, target: &Target) -> bool {
    if proc.var("WEZTERM_PANE") != Some(target.pane.to_string()) {
        return false;
    }
    match target.mux_socket.as_deref() {
        Some(mux) => proc.var("WEZTERM_UNIX_SOCKET").is_some_and(|theirs| same_path(&theirs, mux)),
        None => true,
    }
}

/// Those of `found` (each a pid, with its arguments and environment as
/// macOS gives them) that run in the target's pane.
#[cfg(any(target_os = "macos", test))]
fn procs_from(found: Vec<(u32, Vec<u8>)>, target: &Target) -> Vec<PaneProc> {
    found
        .into_iter()
        .filter_map(|(pid, args)| {
            let (argv, environ) = parse_procargs(&args)?;
            let proc = PaneProc { pid, argv, environ };
            of_pane(&proc, target).then_some(proc)
        })
        .collect()
}

/// A process's arguments and environment out of what macOS's
/// `KERN_PROCARGS2` gives: the count of arguments, the program's path and
/// the NULs padding it, then the arguments and the environment, each ended
/// by a NUL, the environment by an empty one. The environment is kept as
/// `/proc` gives it: each variable ended by a NUL.
#[cfg(any(target_os = "macos", test))]
fn parse_procargs(args: &[u8]) -> Option<(Vec<String>, Vec<u8>)> {
    let argc = usize::try_from(i32::from_ne_bytes(args.get(..4)?.try_into().ok()?)).ok()?;
    let rest = &args[4..];
    let path_end = rest.iter().position(|&b| b == 0)?;
    let rest = &rest[path_end..];
    let start = rest.iter().position(|&b| b != 0).unwrap_or(rest.len());
    let mut strings = rest[start..].split(|&b| b == 0);
    let argv = strings.by_ref().take(argc).map(|arg| String::from_utf8_lossy(arg).into_owned()).collect();
    let mut environ = Vec::new();
    for var in strings.take_while(|var| !var.is_empty()) {
        environ.extend_from_slice(var);
        environ.push(0);
    }
    Some((argv, environ))
}

/// Process `pid`'s environment, each variable ended by a NUL, as `/proc`
/// gives it (Linux) or the kernel (macOS): none for another user's
/// process, or one gone.
#[cfg(all(feature = "host", target_os = "linux"))]
pub(crate) fn environ_of(pid: u32) -> Option<Vec<u8>> {
    std::fs::read(format!("/proc/{pid}/environ")).ok()
}

/// Process `pid`'s environment, as on Linux.
#[cfg(all(feature = "host", target_os = "macos"))]
pub(crate) fn environ_of(pid: u32) -> Option<Vec<u8>> {
    let (_, environ) = parse_procargs(&macos::procargs(pid)?)?;
    Some(environ)
}

/// Process `pid`'s environment: none where it cannot be read.
#[cfg(all(feature = "host", not(any(target_os = "linux", target_os = "macos"))))]
pub(crate) fn environ_of(_pid: u32) -> Option<Vec<u8>> {
    None
}

/// When process `pid` started, as the kernel tells it (macOS). Not read on
/// Linux: what it tells there, boot time plus ticks since, follows the
/// clock as it is now, and one stepped forward since (a Raspberry Pi's at
/// boot) would put the start after notes the process left before.
#[cfg(all(feature = "host", target_os = "macos"))]
pub(crate) fn started_at(pid: u32) -> Option<std::time::SystemTime> {
    macos::started(pid)
}

/// When process `pid` started: not read here.
#[cfg(all(feature = "host", not(target_os = "macos")))]
pub(crate) fn started_at(_pid: u32) -> Option<std::time::SystemTime> {
    None
}

/// Whether process `pid` is the user's own (by its real user), where that
/// can be read: `/proc` says so of any process (Linux), the kernel too
/// (macOS).
#[cfg(feature = "host")]
pub(crate) fn is_mine(pid: u32) -> Option<bool> {
    #[cfg(target_os = "linux")]
    let owner = std::fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("Uid:")?.split_whitespace().next()?.parse::<u32>().ok());
    #[cfg(target_os = "macos")]
    let owner = macos::owner(pid);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let owner: Option<u32> = {
        let _ = pid;
        None
    };
    // SAFETY: getuid takes nothing and cannot fail.
    let me = unsafe { libc::getuid() };
    owner.map(|owner| owner == me)
}

/// Whether process `pid`, which is there, has ended and waits for its
/// parent to reap it (a zombie), where that can be read.
#[cfg(feature = "host")]
pub(crate) fn has_ended(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    return std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| {
            // After the name, which is in parentheses and may hold anything.
            let rest = &stat[stat.rfind(')')? + 1..];
            rest.split_whitespace().next()?.chars().next()
        })
        .is_some_and(|state| matches!(state, 'Z' | 'X'));
    #[cfg(target_os = "macos")]
    return macos::is_zombie(pid);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        false
    }
}

/// A variable as the agent in the pane has it, where that can be read
/// (Linux, macOS): the bridge runs with ssh's environment, not the pane's,
/// and an agent's own folder (`CODEX_HOME`) may be set only in the pane's
/// shell. `None` when no process of the pane's names it.
#[cfg(feature = "host")]
pub(crate) fn pane_env(target: &Target, programs: &[&str], name: &str) -> Option<String> {
    // Another program of the pane (a server run in it with node) may not
    // have it set: the agent's own is looked for on.
    pane_procs(target, programs).iter().find_map(|proc| proc.var(name))
}

/// The ports a process listens on for TCP, where that can be read
/// (Linux, macOS).
pub(crate) fn listening_ports(pid: u32) -> Vec<u16> {
    let mut ports = Vec::new();
    for socket in tcp_sockets(pid).into_iter().filter(|s| s.listening) {
        if !ports.contains(&socket.local) {
            ports.push(socket.local);
        }
    }
    ports
}

/// The ports a process is connected to over TCP (the other end's), where
/// that can be read (Linux, macOS).
#[cfg(feature = "host")]
pub(crate) fn connected_ports(pid: u32) -> Vec<u16> {
    let mut ports = Vec::new();
    for socket in tcp_sockets(pid).into_iter().filter(|s| s.connected) {
        if !ports.contains(&socket.remote) {
            ports.push(socket.remote);
        }
    }
    ports
}

/// A TCP socket of a process's.
#[derive(Debug, PartialEq)]
#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
struct TcpSocket {
    listening: bool,
    connected: bool,
    local: u16,
    remote: u16,
}

/// A process's TCP sockets: its own, found among all the kernel lists.
#[cfg(target_os = "linux")]
fn tcp_sockets(pid: u32) -> Vec<TcpSocket> {
    let mut inodes = std::collections::HashSet::new();
    if let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) {
        for fd in fds.flatten() {
            let Ok(link) = std::fs::read_link(fd.path()) else {
                continue;
            };
            let link = link.to_string_lossy();
            if let Some(inode) = link.strip_prefix("socket:[").and_then(|l| l.strip_suffix(']')) {
                inodes.insert(inode.to_string());
            }
        }
    }
    let port = |address: &str| address.rsplit(':').next().and_then(|p| u16::from_str_radix(p, 16).ok());
    let mut sockets = Vec::new();
    for table in ["tcp", "tcp6"] {
        let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/net/{table}")) else {
            continue;
        };
        for line in text.lines().skip(1) {
            let fields: Vec<&str> = line.split_whitespace().collect();
            // local address, remote, state (0A listening, 01 connected), …, inode.
            let (Some(local), Some(remote), Some(state), Some(inode)) = (fields.get(1), fields.get(2), fields.get(3), fields.get(9))
            else {
                continue;
            };
            if !inodes.contains(*inode) {
                continue;
            }
            if let (Some(local), Some(remote)) = (port(local), port(remote)) {
                sockets.push(TcpSocket {
                    listening: *state == "0A",
                    connected: *state == "01",
                    local,
                    remote,
                });
            }
        }
    }
    sockets
}

/// A process's TCP sockets, as `lsof` tells them (macOS).
#[cfg(target_os = "macos")]
fn tcp_sockets(pid: u32) -> Vec<TcpSocket> {
    let pid = pid.to_string();
    for lsof in ["/usr/sbin/lsof", "lsof"] {
        let out = std::process::Command::new(lsof)
            .args(["-w", "-nP", "-a", "-p", &pid, "-iTCP", "-FfnT"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output();
        if let Ok(out) = out {
            return parse_lsof(&String::from_utf8_lossy(&out.stdout));
        }
    }
    Vec::new()
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn tcp_sockets(_pid: u32) -> Vec<TcpSocket> {
    Vec::new()
}

/// TCP sockets out of `lsof -F fnT`: for each descriptor (`f…`, which lsof
/// 4.95 and later print only when asked for) its
/// addresses (`n127.0.0.1:5000`, `n127.0.0.1:5000->127.0.0.1:6000` once
/// connected) and its state (`TST=LISTEN`).
#[cfg(any(target_os = "macos", test))]
fn parse_lsof(text: &str) -> Vec<TcpSocket> {
    let mut found: Vec<(Option<&str>, Option<&str>)> = Vec::new();
    for line in text.lines() {
        if line.starts_with('f') {
            found.push((None, None));
        } else if let (Some(name), Some(last)) = (line.strip_prefix('n'), found.last_mut()) {
            last.0 = Some(name);
        } else if let (Some(state), Some(last)) = (line.strip_prefix("TST="), found.last_mut()) {
            last.1 = Some(state);
        }
    }
    let port = |address: &str| address.rsplit(':').next().and_then(|port| port.parse::<u16>().ok());
    found
        .into_iter()
        .filter_map(|(name, state)| {
            let (local, remote) = match name?.split_once("->") {
                Some((local, remote)) => (local, port(remote)),
                None => (name?, None),
            };
            Some(TcpSocket {
                listening: state == Some("LISTEN"),
                connected: state == Some("ESTABLISHED"),
                local: port(local)?,
                remote: remote.unwrap_or(0),
            })
        })
        .collect()
}

/// The same file, however its path is written.
pub(crate) fn same_path(a: &str, b: &str) -> bool {
    let canonical = |p: &str| std::fs::canonicalize(p).unwrap_or_else(|_| PathBuf::from(p));
    a == b || canonical(a) == canonical(b)
}


#[cfg(test)]
mod tests {
    use super::*;
    /// What macOS's `KERN_PROCARGS2` gives of a process.
    fn procargs(argv: &[&str], env: &[&str]) -> Vec<u8> {
        let mut args = (argv.len() as i32).to_ne_bytes().to_vec();
        args.extend_from_slice(b"/opt/bin/codex\0\0\0\0");
        for string in argv.iter().chain(env) {
            args.extend_from_slice(string.as_bytes());
            args.push(0);
        }
        // The environment ends with an empty string; what follows is the
        // kernel's own.
        args.extend_from_slice(b"\0ptr_munge=\0\0\0");
        args
    }

    #[test]
    fn a_macos_process_has_its_arguments_and_environment_read() {
        let args = procargs(&["codex", "--yolo"], &["WEZTERM_PANE=5", "HOME=/Users/me"]);
        let (argv, environ) = parse_procargs(&args).unwrap();
        assert_eq!(argv, ["codex", "--yolo"]);
        let proc = PaneProc { pid: 1, argv, environ };
        assert_eq!(proc.var("WEZTERM_PANE").as_deref(), Some("5"));
        assert_eq!(proc.var("HOME").as_deref(), Some("/Users/me"));
        assert_eq!(proc.var("ptr_munge"), None);
        assert_eq!(parse_procargs(&[1, 0]), None);
    }

    #[test]
    fn a_macos_process_is_the_panes_by_its_environment() {
        let target = Target {
            pane: 5,
            agent: "codex".into(),
            cwd: None,
            mux_socket: Some("/tmp/mux.sock".into()),
        };
        let found = vec![
            (10, procargs(&["codex"], &["WEZTERM_PANE=5", "WEZTERM_UNIX_SOCKET=/tmp/mux.sock"])),
            // Another pane's, and the same pane number of another mux's.
            (11, procargs(&["codex"], &["WEZTERM_PANE=6", "WEZTERM_UNIX_SOCKET=/tmp/mux.sock"])),
            (12, procargs(&["codex"], &["WEZTERM_PANE=5", "WEZTERM_UNIX_SOCKET=/tmp/other.sock"])),
        ];
        let pids: Vec<u32> = procs_from(found, &target).iter().map(|proc| proc.pid).collect();
        assert_eq!(pids, [10]);
    }

    #[test]
    fn lsof_tells_the_sockets_listening_and_connected() {
        let text = "p42\nf3\nn127.0.0.1:33965\nTST=LISTEN\nTQR=0\nTQS=0\nf4\nn127.0.0.1:44464->127.0.0.1:33965\n\
                    TST=ESTABLISHED\nf6\nn[::1]:35009\nTST=LISTEN\nf7\nn*:8080\nTST=LISTEN\nf8\nn127.0.0.1:5000->127.0.0.1:6000\nTST=CLOSE_WAIT\n";
        let socket = |listening, connected, local, remote| TcpSocket {
            listening,
            connected,
            local,
            remote,
        };
        assert_eq!(
            parse_lsof(text),
            [
                socket(true, false, 33965, 0),
                socket(false, true, 44464, 33965),
                socket(true, false, 35009, 0),
                socket(true, false, 8080, 0),
                socket(false, false, 5000, 6000),
            ]
        );
    }

    /// What `lsof` tells of a socket of this process's is what `/proc`
    /// does, where both can be asked (the format is macOS's too).
    #[cfg(target_os = "linux")]
    #[test]
    fn lsof_and_proc_agree() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let pid = std::process::id().to_string();
        let Ok(out) = std::process::Command::new("lsof")
            .args(["-w", "-nP", "-a", "-p", &pid, "-iTCP", "-FfnT"])
            .stderr(std::process::Stdio::null())
            .output()
        else {
            eprintln!("no lsof here");
            return;
        };
        let told = parse_lsof(&String::from_utf8_lossy(&out.stdout));
        assert!(told.contains(&TcpSocket {
            listening: true,
            connected: false,
            local: port,
            remote: 0,
        }));
        assert!(listening_ports(std::process::id()).contains(&port));
    }

}
