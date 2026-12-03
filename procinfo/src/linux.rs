#![cfg(target_os = "linux")]
use super::*;

impl From<&str> for LocalProcessStatus {
    fn from(s: &str) -> Self {
        match s {
            "R" => Self::Run,
            "S" => Self::Sleep,
            "D" => Self::Idle,
            "Z" => Self::Zombie,
            "T" => Self::Stop,
            "t" => Self::Tracing,
            "X" | "x" => Self::Dead,
            "K" => Self::Wakekill,
            "W" => Self::Waking,
            "P" => Self::Parked,
            _ => Self::Unknown,
        }
    }
}

impl ProcessIdentity {
    pub fn of(pid: u32) -> Option<Self> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // The name is in parentheses and may hold anything, a `)` included:
        // the fields start after the last one.
        let (_, fields) = stat.rsplit_once(')')?;
        let fields: Vec<&str> = fields.split_whitespace().collect();
        if matches!(fields.first(), Some(&"Z") | Some(&"X") | Some(&"x") | None) {
            return None;
        }
        let ppid = fields.get(1)?.parse().ok()?;
        let start_time = fields.get(19)?.parse().ok()?;
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        // `Uid:` real, effective, saved, filesystem.
        let uid = status
            .lines()
            .find_map(|line| line.strip_prefix("Uid:"))?
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()?;
        Some(Self {
            pid,
            ppid,
            uid,
            start_time,
        })
    }
}

impl LocalProcessInfo {
    pub fn current_working_dir(pid: u32) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/{}/cwd", pid)).ok()
    }

    pub fn executable_path(pid: u32) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/{}/exe", pid)).ok()
    }

    /// The terminal `pid` runs on, its controlling terminal, as a path that
    /// opens it: the first of its standard streams that is that terminal.
    /// `None` when it has none, or reads and writes it through none of them.
    pub fn terminal(pid: u32) -> Option<PathBuf> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let (major, minor) = terminal_of_stat(&stat)?;
        (0..3)
            .map(|fd| PathBuf::from(format!("/proc/{pid}/fd/{fd}")))
            .find(|path| {
                std::fs::metadata(path).is_ok_and(|meta| {
                    meta.file_type().is_char_device()
                        && libc::major(meta.rdev()) == major
                        && libc::minor(meta.rdev()) == minor
                })
            })
    }

    /// The argument vector of one process: a single `/proc` file read,
    /// unlike `with_root_pid` which scans the whole process table. `None`
    /// when the process is gone or exposes no cmdline (kernel threads).
    pub fn argv_for_pid(pid: u32) -> Option<Vec<String>> {
        let data = std::fs::read(format!("/proc/{}/cmdline", pid)).ok()?;
        let data = data.strip_suffix(&[0]).unwrap_or(&data);
        if data.is_empty() {
            return None;
        }
        Some(
            data.split(|&c| c == 0)
                .map(|arg| String::from_utf8_lossy(arg).to_string())
                .collect(),
        )
    }

    pub fn with_root_pid(pid: u32) -> Option<Self> {
        use libc::pid_t;

        let pid = pid as pid_t;

        fn all_pids() -> Vec<pid_t> {
            let mut pids = vec![];
            if let Ok(dir) = std::fs::read_dir("/proc") {
                for entry in dir {
                    if let Ok(entry) = entry {
                        if let Ok(file_type) = entry.file_type() {
                            if file_type.is_dir() {
                                if let Some(name) = entry.file_name().to_str() {
                                    if let Ok(pid) = name.parse::<pid_t>() {
                                        pids.push(pid);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            pids
        }

        struct LinuxStat {
            pid: pid_t,
            name: String,
            status: String,
            ppid: pid_t,
            // Time process started after boot, measured in ticks
            starttime: u64,
        }

        fn info_for_pid(pid: pid_t) -> Option<LinuxStat> {
            let data = std::fs::read_to_string(format!("/proc/{}/stat", pid)).ok()?;
            let (_pid_space, name) = data.split_once('(')?;
            let (name, fields) = name.rsplit_once(')')?;
            let fields = fields.split_whitespace().collect::<Vec<_>>();

            Some(LinuxStat {
                pid,
                name: name.to_string(),
                status: fields.first()?.to_string(),
                ppid: fields.get(1)?.parse().ok()?,
                starttime: fields.get(19)?.parse().ok()?,
            })
        }

        fn exe_for_pid(pid: pid_t) -> PathBuf {
            std::fs::read_link(format!("/proc/{}/exe", pid)).unwrap_or_else(|_| PathBuf::new())
        }

        fn cwd_for_pid(pid: pid_t) -> PathBuf {
            LocalProcessInfo::current_working_dir(pid as u32).unwrap_or_else(PathBuf::new)
        }

        fn parse_cmdline(pid: pid_t) -> Vec<String> {
            let data = match std::fs::read(format!("/proc/{}/cmdline", pid)) {
                Ok(data) => data,
                Err(_) => return vec![],
            };

            let mut args = vec![];

            let data = data.strip_suffix(&[0]).unwrap_or(&data);

            for arg in data.split(|&c| c == 0) {
                args.push(String::from_utf8_lossy(arg).to_owned().to_string());
            }

            args
        }

        let procs: Vec<_> = all_pids().into_iter().filter_map(info_for_pid).collect();

        fn build_proc(info: &LinuxStat, procs: &[LinuxStat]) -> LocalProcessInfo {
            let mut children = HashMap::new();

            for kid in procs {
                if kid.ppid == info.pid {
                    children.insert(kid.pid as u32, build_proc(kid, procs));
                }
            }

            let executable = exe_for_pid(info.pid);
            let name = info.name.clone();
            let argv = parse_cmdline(info.pid);

            LocalProcessInfo {
                pid: info.pid as _,
                ppid: info.ppid as _,
                name,
                executable,
                cwd: cwd_for_pid(info.pid),
                argv,
                start_time: info.starttime,
                status: info.status.as_str().into(),
                children,
            }
        }

        if let Some(info) = procs.iter().find(|info| info.pid == pid) {
            Some(build_proc(info, &procs))
        } else {
            None
        }
    }
}

/// The major and minor numbers of the controlling terminal named in a
/// `/proc/<pid>/stat` line, its `tty_nr`; `None` when there is none.
fn terminal_of_stat(stat: &str) -> Option<(u32, u32)> {
    let (_, fields) = stat.rsplit_once(')')?;
    // After the name: state, ppid, pgrp, session, tty_nr. Printed signed.
    let tty_nr = fields.split_whitespace().nth(4)?.parse::<i64>().ok()? as u32;
    if tty_nr == 0 {
        return None;
    }
    // The kernel's own packing of a device number, not glibc's.
    Some((
        (tty_nr >> 8) & 0xfff,
        (tty_nr & 0xff) | ((tty_nr >> 12) & 0xfff00),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stat(name: &str, tty_nr: i64) -> String {
        format!("4242 ({name}) S 1 4242 4242 {tty_nr} 4242 4194560 0 0 0 0 0 0 0 0 20 0 1 0 1")
    }

    #[test]
    fn a_stat_line_names_its_terminal() {
        // /dev/pts/13.
        assert_eq!(terminal_of_stat(&stat("claude", 34829)), Some((136, 13)));
        // /dev/pts/300: the minor's high bits sit above the major.
        assert_eq!(terminal_of_stat(&stat("claude", 1083436)), Some((136, 300)));
        // Whatever the name holds.
        assert_eq!(
            terminal_of_stat(&stat("a) S 1 2 3 0 (b", 34829)),
            Some((136, 13))
        );
        assert_eq!(terminal_of_stat(&stat("daemon", 0)), None);
        assert_eq!(terminal_of_stat("4242 (cut short) S 1"), None);
    }
}
