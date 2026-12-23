//! The processes of a pane on Windows, where no `/proc` tells of them: a
//! library asks for all but the ports, for which there is one call below.

use super::{of_pane, PaneProc, Target, TcpSocket};
use std::ffi::OsString;
#[cfg(windows)]
use std::os::windows::io::OwnedHandle;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use sysinfo::{Pid, Process, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

/// Only inspect command lines and environments after checking ownership.
pub(super) fn named(names: &[&str], target: &Target) -> Vec<PaneProc> {
    let Ok(mut system) = System::new() else {
        return Vec::new();
    };
    let nothing = ProcessRefreshKind::nothing().without_tasks();
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, nothing);
    // What costs more to ask is asked of these alone.
    let mut found: Vec<Pid> = system
        .processes()
        .iter()
        .filter(|(_, process)| goes_by(&process.name().to_string_lossy(), names))
        .map(|(pid, _)| *pid)
        .collect();
    let me = Pid::from_u32(std::process::id());
    found.push(me);
    let owners = nothing.with_user(UpdateKind::Always);
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&found), true, owners);
    found.pop();
    let Some(mine) = system.process(me).and_then(Process::user_id).cloned() else {
        return Vec::new();
    };
    found.retain(|pid| system.process(*pid).and_then(Process::user_id) == Some(&mine));
    if found.is_empty() {
        return Vec::new();
    }
    let more = owners.with_cmd(UpdateKind::Always).with_environ(UpdateKind::Always);
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&found), true, more);
    found
        .iter()
        .filter_map(|pid| system.process(*pid))
        .filter(|process| process.user_id() == Some(&mine))
        .filter_map(|process| {
            let mut proc = PaneProc {
                pid: process.pid().as_u32(),
                environ: selected(process.environ(), &["WEZTERM_PANE", "WEZTERM_UNIX_SOCKET"]),
                argv: Vec::new(),
            };
            if !of_pane(&proc, target) {
                return None;
            }
            let keys: &[&str] = match target.agent.as_str() {
                "claude" => &["CLAUDE_CONFIG_DIR"],
                "codex" => &["CODEX_HOME"],
                "pi" | "omp" => &["PI_CODING_AGENT_DIR"],
                "opencode" => &["USERPROFILE", "XDG_STATE_HOME", "OPENCODE_PASSWORD", "OPENCODE_SERVER_PASSWORD"],
                _ => &[],
            };
            proc.environ.extend(selected(process.environ(), keys));
            proc.argv = process
                .cmd()
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            Some(proc)
        })
        .collect()
}

/// Whether a program's file is one of `names`, which Windows takes in
/// either case.
fn goes_by(file: &str, names: &[&str]) -> bool {
    let bare = |name: &str| {
        let name = name.to_ascii_lowercase();
        name.strip_suffix(".exe")
            .map(str::to_string)
            .unwrap_or(name)
    };
    let file = bare(file);
    names.iter().any(|name| bare(name) == file)
}

/// sysinfo reads a process's environment as a block. Keep only what this
/// lookup uses, with Windows' case-insensitive names in canonical form.
fn selected(environ: &[OsString], names: &[&str]) -> Vec<u8> {
    let mut all = Vec::new();
    for var in environ {
        let var = var.to_string_lossy();
        let Some((name, value)) = var.split_once('=') else { continue };
        let Some(key) = names.iter().find(|key| key.eq_ignore_ascii_case(name)) else { continue };
        all.extend_from_slice(key.as_bytes());
        all.push(b'=');
        all.extend_from_slice(value.as_bytes());
        all.push(0);
    }
    all
}

/// What `tell` makes of process `pid`, asked `kind` of: none for one gone.
fn of<T>(
    pid: u32,
    kind: ProcessRefreshKind,
    tell: impl FnOnce(&Process) -> Option<T>,
) -> Option<T> {
    let pid = Pid::from_u32(pid);
    let mut system = System::new().ok()?;
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&[pid]), true, kind.without_tasks());
    system.process(pid).and_then(tell)
}

pub(super) fn environ(pid: u32) -> Option<Vec<u8>> {
    if is_mine(pid) != Some(true) {
        return None;
    }
    let kind = ProcessRefreshKind::nothing().with_environ(UpdateKind::Always);
    of(pid, kind, |process| {
        if process.environ().is_empty() {
            return None;
        }
        // A readable environment without a pane is a mismatch, not a
        // reason to fall back to the process's start time.
        let mut pane = selected(process.environ(), &["WEZTERM_PANE"]);
        if pane.is_empty() {
            pane.push(0);
        }
        Some(pane)
    })
}

pub(super) fn parent(pid: u32) -> Option<u32> {
    of(pid, ProcessRefreshKind::nothing(), Process::parent).map(Pid::as_u32)
}

pub(super) fn started(pid: u32) -> Option<SystemTime> {
    // Nothing for one it may not ask: 1970, which it is not.
    let seconds = of(pid, ProcessRefreshKind::nothing(), |process| {
        Some(process.start_time())
    })?;
    (seconds > 0).then(|| UNIX_EPOCH + Duration::from_secs(seconds))
}

pub(super) fn is_mine(pid: u32) -> Option<bool> {
    let both = [pid, std::process::id()].map(Pid::from_u32);
    let mut system = System::new().ok()?;
    let user = ProcessRefreshKind::nothing()
        .with_user(UpdateKind::Always)
        .without_tasks();
    system.refresh_processes_specifics(ProcessesToUpdate::Some(&both), true, user);
    let [theirs, mine] = both.map(|pid| system.process(pid).and_then(Process::user_id));
    Some(theirs? == mine?)
}

pub(super) fn folder(pid: u32) -> Option<PathBuf> {
    let kind = ProcessRefreshKind::nothing().with_cwd(UpdateKind::Always);
    // Without the slash Windows keeps it with.
    of(pid, kind, |process| {
        process.cwd().map(|folder| folder.components().collect())
    })
}

pub(super) fn program(pid: u32) -> Option<PathBuf> {
    let kind = ProcessRefreshKind::nothing().with_exe(UpdateKind::Always);
    of(pid, kind, |process| process.exe().map(PathBuf::from))
}

/// Process `pid`, held open to see it end.
#[cfg(windows)]
pub(super) fn open(pid: u32) -> std::io::Result<OwnedHandle> {
    use std::os::windows::io::FromRawHandle;
    use winapi::um::processthreadsapi::OpenProcess;
    use winapi::um::winnt::SYNCHRONIZE;
    // SAFETY: takes numbers alone; what it gives is looked at before use.
    let process = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
    if process.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a handle just opened, this one's alone: closed once, as it goes.
    Ok(unsafe { OwnedHandle::from_raw_handle(process.cast()) })
}

/// Whether a process held open runs still.
#[cfg(windows)]
pub(super) fn runs_still(process: &OwnedHandle) -> bool {
    use std::os::windows::io::AsRawHandle;
    use winapi::shared::winerror::WAIT_TIMEOUT;
    use winapi::um::synchapi::WaitForSingleObject;
    // SAFETY: the handle is open for as long as it is lent.
    unsafe { WaitForSingleObject(process.as_raw_handle().cast(), 0) == WAIT_TIMEOUT }
}

/// Whether process `pid` runs. One this user may not open does, as one that
/// refuses a signal does on Unix.
#[cfg(windows)]
pub(super) fn runs(pid: u32) -> bool {
    use winapi::shared::winerror::ERROR_ACCESS_DENIED;
    match open(pid) {
        Ok(process) => runs_still(&process),
        Err(err) => err.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32),
    }
}

#[cfg(windows)]
pub(super) fn tcp_sockets(pid: u32) -> Vec<TcpSocket> {
    use winapi::shared::ws2def::{AF_INET, AF_INET6};
    let mut found = Vec::new();
    for (family, row) in [(AF_INET, ROW), (AF_INET6, ROW_V6)] {
        if let Some(table) = tcp_table(family as u32) {
            found.extend(sockets_in(&table, row, pid));
        }
    }
    found
}

/// The system's list of TCP sockets of one address family, each with the
/// process it is of: how many, then one row after the other.
#[cfg(windows)]
fn tcp_table(family: u32) -> Option<Vec<u32>> {
    use winapi::shared::iprtrmib::TCP_TABLE_OWNER_PID_ALL;
    use winapi::shared::winerror::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
    use winapi::um::iphlpapi::GetExtendedTcpTable;
    // It tells how much room it needs, which may be more the next time.
    let mut room = vec![0u32; 16 << 10];
    for _ in 0..8 {
        let mut size = (room.len() * 4) as u32;
        // SAFETY: it writes at most `size` bytes to `room`, which has that
        // many, and one number to `size`; both outlive the call.
        let said = unsafe {
            GetExtendedTcpTable(
                room.as_mut_ptr().cast(),
                &mut size,
                0,
                family,
                TCP_TABLE_OWNER_PID_ALL,
                0,
            )
        };
        match said {
            NO_ERROR => return Some(room),
            ERROR_INSUFFICIENT_BUFFER => room.resize(size as usize / 4 + 1024, 0),
            _ => return None,
        }
    }
    None
}

/// Where in a row of that list each thing is, and how long a row is, in
/// numbers of 32 bits.
#[derive(Clone, Copy)]
struct Row {
    long: usize,
    state: usize,
    local: usize,
    remote: usize,
    pid: usize,
}

/// `MIB_TCPROW_OWNER_PID` and `MIB_TCP6ROW_OWNER_PID`.
const ROW: Row = Row {
    long: 6,
    state: 0,
    local: 2,
    remote: 4,
    pid: 5,
};
const ROW_V6: Row = Row {
    long: 14,
    state: 12,
    local: 5,
    remote: 11,
    pid: 13,
};

/// The sockets of process `pid` in such a list.
fn sockets_in(table: &[u32], row: Row, pid: u32) -> Vec<TcpSocket> {
    /// `MIB_TCP_STATE_LISTEN` and `MIB_TCP_STATE_ESTAB`.
    const LISTENING: u32 = 2;
    const CONNECTED: u32 = 5;
    let Some((&many, rows)) = table.split_first() else {
        return Vec::new();
    };
    // A port is as it goes over the network, in the number's first two bytes.
    let port = |number: u32| {
        let bytes = number.to_ne_bytes();
        u16::from_be_bytes([bytes[0], bytes[1]])
    };
    rows.chunks_exact(row.long)
        .take(many as usize)
        .filter(|cells| cells[row.pid] == pid)
        .map(|cells| TcpSocket {
            listening: cells[row.state] == LISTENING,
            connected: cells[row.state] == CONNECTED,
            local: port(cells[row.local]),
            remote: port(cells[row.remote]),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A child as an agent in a pane is: its own name, folder, arguments
    /// and environment.
    struct Child(std::process::Child);

    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn a_program_is_told_with_its_arguments_environment_folder_and_parent() {
        let dir = tempfile::tempdir().unwrap();
        let mut command = crate::process::resting();
        let target = Target { pane: 7, agent: "codex".into(), ..Target::default() };
        let name = if cfg!(windows) { "PING" } else { "SLEEP" };
        let child = command
            .env("WEZTERM_PANE", "7")
            .env("CODEX_HOME", "local directory")
            .env("OPENCODE_PASSWORD", "unrelated")
            .env("LAST", "a b")
            .current_dir(dir.path())
            .spawn()
            .unwrap();
        let child = Child(child);
        let pid = child.0.id();
        // It is there before it runs its own program, with its name.
        let mut found = None;
        for _ in 0..100 {
            found = named(&["other", name], &target)
                .into_iter()
                .find(|proc| proc.pid == pid);
            if found.as_ref().is_some_and(|proc| !proc.argv.is_empty()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let found = found.expect("the child, by its name");
        assert_eq!(
            found.argv.last().map(String::as_str),
            command.get_args().last().and_then(|arg| arg.to_str())
        );
        assert_eq!(found.var("WEZTERM_PANE").as_deref(), Some("7"));
        assert_eq!(found.var("CODEX_HOME").as_deref(), Some("local directory"));
        assert_eq!(found.var("LAST"), None);
        assert_eq!(found.var("OPENCODE_PASSWORD"), None);
        assert_eq!(environ(pid).unwrap(), b"WEZTERM_PANE=7\0");
        let other = Target { pane: 8, ..target.clone() };
        assert!(named(&[name], &other).iter().all(|proc| proc.pid != pid));
        assert_eq!(parent(pid), Some(std::process::id()));
        assert_eq!(is_mine(pid), Some(true));
        let real = |path: PathBuf| std::fs::canonicalize(path).unwrap();
        assert_eq!(folder(pid).map(real), Some(real(dir.path().into())));
        assert!(super::program(pid).is_some_and(|program| program.is_file()));
        let since = SystemTime::now()
            .duration_since(started(pid).unwrap())
            .unwrap_or_default();
        assert!(since < Duration::from_secs(60), "{since:?}");
        assert!(named(&[&name[1..]], &target).iter().all(|proc| proc.pid != pid));

        drop(child);
        // The system may list it for a moment more.
        for _ in 0..100 {
            if started(pid).is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(
            (started(pid), parent(pid), is_mine(pid), environ(pid)),
            (None, None, None, None)
        );
    }

    #[test]
    fn a_program_goes_by_its_name_with_or_without_its_ending() {
        let names = ["claude", "claude.exe", "node"];
        for file in ["claude.exe", "Claude.EXE", "claude", "node.exe"] {
            assert!(goes_by(file, &names), "{file}");
        }
        for file in ["claude-helper.exe", "claude.exe.old", "exe", ".exe", ""] {
            assert!(!goes_by(file, &names), "{file}");
        }
    }

    #[test]
    fn a_processes_sockets_are_read_out_of_the_systems_list() {
        // As the network has a port: 9300, then 51234.
        let at = |port: u16| {
            let [high, low] = port.to_be_bytes();
            u32::from_ne_bytes([high, low, 0, 0])
        };
        let socket = |listening, connected, local, remote| TcpSocket {
            listening,
            connected,
            local,
            remote,
        };
        #[rustfmt::skip]
        let table = [
            4,
            2, 0x0100_007f, at(9300), 0, 0, 40,
            5, 0x0100_007f, at(9300), 0x0100_007f, at(51234), 40,
            // Another process's, and one that is closing.
            2, 0, at(80), 0, 0, 41,
            8, 0x0100_007f, at(9300), 0x0100_007f, at(51235), 40,
            // Past the four: what the room held before.
            2, 0, at(81), 0, 0, 40,
        ];
        assert_eq!(
            sockets_in(&table, ROW, 40),
            [
                socket(true, false, 9300, 0),
                socket(false, true, 9300, 51234),
                socket(false, false, 9300, 51235)
            ]
        );
        #[rustfmt::skip]
        let table = [
            1,
            0, 0, 0, 0x0100_0000, 0, at(4096), 0, 0, 0, 0, 0, 0, 2, 40,
        ];
        assert_eq!(
            sockets_in(&table, ROW_V6, 40),
            [socket(true, false, 4096, 0)]
        );
        // Fewer rows than it says, or nothing at all.
        assert_eq!(sockets_in(&[9, 2, 0], ROW, 40), []);
        assert_eq!(sockets_in(&[], ROW, 40), []);
    }

    /// The rows are read by where the system's own structures have them.
    #[cfg(windows)]
    #[test]
    fn a_row_is_laid_out_as_the_system_has_it() {
        use std::mem::{offset_of, size_of};
        use winapi::shared::tcpmib::{MIB_TCP6ROW_OWNER_PID as V6, MIB_TCPROW_OWNER_PID as V4};
        let told =
            |row: Row| [row.long, row.state, row.local, row.remote, row.pid].map(|at| at * 4);
        let v4 = [
            size_of::<V4>(),
            offset_of!(V4, dwState),
            offset_of!(V4, dwLocalPort),
            offset_of!(V4, dwRemotePort),
            offset_of!(V4, dwOwningPid),
        ];
        let v6 = [
            size_of::<V6>(),
            offset_of!(V6, dwState),
            offset_of!(V6, dwLocalPort),
            offset_of!(V6, dwRemotePort),
            offset_of!(V6, dwOwningPid),
        ];
        assert_eq!(told(ROW), v4);
        assert_eq!(told(ROW_V6), v6);
    }

    #[cfg(windows)]
    #[test]
    fn this_process_runs_and_listens() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let me = std::process::id();
        let port = listener.local_addr().unwrap().port();
        assert!(tcp_sockets(me)
            .iter()
            .any(|socket| socket.listening && socket.local == port));
        assert!(runs(me));
        assert!(!runs(0));
    }
}
