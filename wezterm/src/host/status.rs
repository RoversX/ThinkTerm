//! What this computer is doing: its processors, memory, network, disks and
//! busiest programs. Said as `/proc` and `df` say it to the phone's script
//! on Linux (`thinkterm-mobile`'s `monitor`), which one reader takes in,
//! for a system that has no `sh` to say it with.
//!
//! It only reads. Programs are told by their names, never by their paths or
//! arguments.

use std::collections::{HashMap, HashSet};
use std::convert::TryInto;
use std::fmt::Write as _;
use std::io::Write;
use std::process::Command;
use std::time::{Duration, Instant};
use sysinfo::{
    CpuRefreshKind, DiskRefreshKind, Disks, MemoryRefreshKind, Pid, Process,
    ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind, Users,
};

#[cfg(windows)]
#[path = "windows.rs"]
mod os;

/// How many of the busiest programs, by processor and by memory, are told.
const TOP: usize = 30;

/// What is slow to read, or seldom changes, is read every so many samples.
const SELDOM: u32 = 5;

/// The first list of programs comes this soon: what each used since the
/// reading before it.
const FIRST_LIST: Duration = Duration::from_secs(1);

pub fn stats(interval: u32, samples: u32, out: &mut dyn Write) -> anyhow::Result<()> {
    let mut meter = Meter::new()?;
    say(out, &meter.about())?;
    for nth in 0..samples {
        say(out, &meter.sample(nth))?;
        // After the last one too: whoever asked starts the next run as this
        // one ends, and its first reading is as far from this one's last.
        std::thread::sleep(Duration::from_secs(interval.into()));
    }
    Ok(())
}

pub fn processes(
    interval: u32,
    samples: u32,
    find: Option<&str>,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    let find = find.unwrap_or_default().to_lowercase();
    let mut programs = Programs::new()?;
    programs.read();
    std::thread::sleep(FIRST_LIST);
    for _ in 0..samples {
        let list = list_of(&programs.read(), &find);
        say(out, &list)?;
        std::thread::sleep(Duration::from_secs(interval.into()));
    }
    Ok(())
}

/// A whole sample at a time, gone before the wait for the next.
fn say(out: &mut dyn Write, text: &str) -> anyhow::Result<()> {
    out.write_all(text.as_bytes())
        .and_then(|()| out.flush())
        .map_err(crate::stdout_error)
}

/// One processor's time since the computer started, in units of 100 ns.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Times {
    user: u64,
    system: u64,
    idle: u64,
}

struct Interface {
    name: String,
    hardware: bool,
    received: u64,
    transmitted: u64,
    addresses: Vec<(std::net::Ipv4Addr, u8)>,
}

struct Meter {
    system: System,
    disks: Disks,
    #[cfg(not(windows))]
    networks: sysinfo::Networks,
    /// The computer's uptime when this began, in whole seconds, and when
    /// that was: for a system that gives no finer one.
    began: (u64, Instant),
    /// Each processor's time added up here, and until when: for a system
    /// that gives only how busy each is.
    summed: (Vec<Times>, Instant),
    has_nvidia: bool,
}

impl Meter {
    fn new() -> anyhow::Result<Self> {
        let mut system = System::new()?;
        system.refresh_cpu_list(CpuRefreshKind::nothing());
        let now = Instant::now();
        Ok(Self {
            system,
            disks: Disks::new()?,
            #[cfg(not(windows))]
            networks: sysinfo::Networks::new()?,
            began: (System::uptime().unwrap_or(0), now),
            summed: (Vec::new(), now),
            has_nvidia: false,
        })
    }

    /// What this computer is, said once a run.
    fn about(&mut self) -> String {
        let mut text = String::new();
        // The first line names the kind of system: a run starts over with it.
        let kind = std::env::consts::OS;
        let _ = writeln!(text, "@{kind}\n@osid {kind}");
        let mut tell = |tag: &str, value: Option<String>| {
            if let Some(value) = value.filter(|value| !value.trim().is_empty()) {
                let _ = writeln!(text, "@{tag} {}", one_line(&value));
            }
        };
        tell("host", System::host_name().ok());
        tell("kernel", kernel());
        tell("arch", Some(System::cpu_arch()));
        tell("os", System::long_os_version().ok());
        tell(
            "cpu",
            self.system
                .cpus()
                .first()
                .map(|cpu| cpu.brand().to_string()),
        );

        let driver = nvidia(&["--query-gpu=driver_version", "--format=csv,noheader"]);
        self.has_nvidia = driver.is_some();
        if let Some(driver) = driver {
            tell("gpudriver", driver.lines().next().map(str::to_string));
            tell("cuda", nvidia(&[]).as_deref().and_then(cuda_version));
        }

        // Its own network cards: what goes through any other interface (a
        // tunnel, a virtual machine's) goes through one of them as well.
        interface_info(&mut text, self.interfaces(true));
        text
    }

    fn sample(&mut self, nth: u32) -> String {
        let mut text = String::from("@t\n");
        let _ = writeln!(text, "@f /proc/uptime\n{:.2}", self.uptime());
        self.processors(&mut text);
        self.memory(&mut text);
        interface_counters(&mut text, self.interfaces(false));
        self.disks(nth, &mut text);
        if self.has_nvidia {
            gpus(nth, &mut text);
        }
        text.push_str("@e\n");
        text
    }

    fn uptime(&self) -> f64 {
        let (whole, since) = self.began;
        uptime().unwrap_or_else(|| whole as f64 + since.elapsed().as_secs_f64())
    }

    fn processors(&mut self, text: &mut String) {
        let each = match processor_times() {
            Some(each) => each,
            None => self.summed_times(),
        };
        text.push_str("@f /proc/stat\n");
        let mut all = Times::default();
        for times in &each {
            all.user += times.user;
            all.system += times.system;
            all.idle += times.idle;
        }
        let mut line = |name: String, times: &Times| {
            let _ = writeln!(
                text,
                "{name} {} 0 {} {} 0 0 0 0",
                times.user, times.system, times.idle
            );
        };
        line("cpu".into(), &all);
        for (n, times) in each.iter().enumerate() {
            line(format!("cpu{n}"), times);
        }
    }

    /// Each processor's time so far, added up from how busy it was since the
    /// reading before; what of it was the system's is not known.
    fn summed_times(&mut self) -> Vec<Times> {
        self.system.refresh_cpu_usage();
        let (sums, until) = &mut self.summed;
        let gone = until.elapsed().as_nanos() as u64 / 100;
        *until = Instant::now();
        sums.resize(self.system.cpus().len(), Times::default());
        for (sum, cpu) in sums.iter_mut().zip(self.system.cpus()) {
            let busy = f64::from(cpu.usage()).clamp(0.0, 100.0) / 100.0;
            let busy = (gone as f64 * busy) as u64;
            sum.user += busy;
            sum.idle += gone - busy;
        }
        sums.clone()
    }

    fn memory(&mut self, text: &mut String) {
        self.system
            .refresh_memory_specifics(MemoryRefreshKind::nothing().with_ram().with_swap());
        let available = self.system.available_memory();
        // What is available is what is free and what is kept of files.
        let cached = file_cache().unwrap_or(0).min(available);
        let (swap, swapped) =
            page_files().unwrap_or_else(|| (self.system.total_swap(), self.system.used_swap()));
        text.push_str("@f /proc/meminfo\n");
        for (name, bytes) in [
            ("MemTotal", self.system.total_memory()),
            ("MemFree", available - cached),
            ("MemAvailable", available),
            ("Cached", cached),
            ("SwapTotal", swap),
            ("SwapFree", swap.saturating_sub(swapped)),
        ] {
            let _ = writeln!(text, "{name}: {} kB", bytes / 1024);
        }
    }

    #[cfg(windows)]
    fn interfaces(&mut self, addresses: bool) -> Vec<Interface> {
        os::interfaces(addresses)
    }

    #[cfg(not(windows))]
    fn interfaces(&mut self, _: bool) -> Vec<Interface> {
        self.networks.refresh(true);
        self.networks
            .iter()
            .map(|(name, network)| Interface {
                name: name.to_string_lossy().into_owned(),
                hardware: false,
                received: network.total_received(),
                transmitted: network.total_transmitted(),
                addresses: network
                    .ip_networks()
                    .iter()
                    .filter_map(|ip| match ip.addr {
                        std::net::IpAddr::V4(v4) => Some((v4, ip.prefix)),
                        _ => None,
                    })
                    .collect(),
            })
            .collect()
    }

    fn disks(&mut self, nth: u32, text: &mut String) {
        let what = DiskRefreshKind::nothing().with_io_usage().with_storage();
        self.disks.refresh_specifics(true, what);
        text.push_str("@f /proc/diskstats\n");
        // A disk with two places in the file system is one disk. Its id
        // alone does not tell: a copy of a disk has the same.
        let mut counted = HashSet::new();
        for disk in self.disks.iter() {
            let place = disk.mount_point().to_string_lossy();
            if disk
                .id()
                .map_or(true, |id| counted.insert((id, disk.total_space())))
            {
                let usage = disk.usage();
                let _ = writeln!(
                    text,
                    "0 0 {} 0 0 {} 0 0 0 {}",
                    word(&place),
                    usage.total_read_bytes / 512,
                    usage.total_written_bytes / 512
                );
            }
        }
        if nth % SELDOM == 0 {
            text.push_str("@df\n");
            for disk in self.disks.iter().filter(|disk| disk.total_space() > 0) {
                let (total, free) = (disk.total_space(), disk.available_space());
                let used = total.saturating_sub(free);
                let place = disk.mount_point().to_string_lossy();
                let _ = writeln!(
                    text,
                    "{} {} {} {} {}% {}",
                    word(&place),
                    total / 1024,
                    used / 1024,
                    free / 1024,
                    (used as u128 * 100).div_ceil(total as u128),
                    one_line(&place)
                );
            }
        }
    }
}

/// NVIDIA's cards, as its own tool tells of them.
fn gpus(nth: u32, text: &mut String) {
    let cards = nvidia(&[
        "--query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu,fan.speed,power.draw,power.limit,uuid",
        "--format=csv,noheader,nounits",
    ]);
    text.push_str("@gpu\n");
    for card in cards.as_deref().unwrap_or_default().lines() {
        let _ = writeln!(text, "{card}");
    }
    if nth % SELDOM == 0 {
        let apps = nvidia(&[
            "--query-compute-apps=gpu_uuid,pid,used_memory,process_name",
            "--format=csv,noheader,nounits",
        ]);
        text.push_str("@gpuapps\n");
        for app in apps
            .as_deref()
            .unwrap_or_default()
            .lines()
            .filter_map(without_path)
        {
            let _ = writeln!(text, "{app}");
        }
    }
}

/// A program on a card with only the last part of its path.
fn without_path(line: &str) -> Option<String> {
    let mut columns = line.splitn(4, ',').map(str::trim);
    let (uuid, pid, used, path) = (
        columns.next()?,
        columns.next()?,
        columns.next()?,
        columns.next()?,
    );
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    Some(format!("{uuid}, {pid}, {used}, {name}"))
}

fn cuda_version(said: &str) -> Option<String> {
    let (_, rest) = said.split_once("CUDA Version: ")?;
    rest.split_whitespace().next().map(str::to_string)
}

/// What NVIDIA's tool prints; none where there is none, or no card.
fn nvidia(args: &[&str]) -> Option<String> {
    let mut command = Command::new("nvidia-smi");
    command.args(args).stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(winapi::um::winbase::CREATE_NO_WINDOW);
    }
    let output = command.output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// `text` without anything that would end its line.
fn one_line(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .into()
}

/// `text` as one column of a line.
fn word(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_whitespace() || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect()
}

/// The variable a person's own name is in.
const USER: &str = if cfg!(windows) { "USERNAME" } else { "USER" };

/// A program that runs, as one reading found it.
#[derive(Clone, Debug, PartialEq)]
struct Program {
    pid: u32,
    name: String,
    user: String,
    /// Percent of one processor since the reading before; none for one that
    /// was not there then.
    cpu: Option<f32>,
    memory: u64,
}

struct Programs {
    system: System,
    users: Users,
    /// The time each had run for at the reading before, in milliseconds,
    /// and when that was. A program is known by its id and its start: an id
    /// used again is another program.
    before: (HashMap<(u32, u64), u64>, Instant),
}

impl Programs {
    fn new() -> anyhow::Result<Self> {
        let mut users = Users::new()?;
        users.refresh();
        Ok(Self {
            system: System::new()?,
            users,
            before: (HashMap::new(), Instant::now()),
        })
    }

    fn read(&mut self) -> Vec<Program> {
        let what = ProcessRefreshKind::nothing()
            .with_cpu()
            .with_memory()
            .with_user(UpdateKind::OnlyIfNotSet)
            .without_tasks();
        self.system
            .refresh_processes_specifics(ProcessesToUpdate::All, true, what);
        let (before, at) = &self.before;
        let gone = at.elapsed().as_secs_f64() * 1000.0;
        let mut ran = HashMap::new();
        let mut programs = Vec::new();
        let own = self
            .system
            .process(Pid::from_u32(std::process::id()))
            .and_then(Process::user_id);
        for (pid, process) in self.system.processes() {
            // The time nothing runs is given to a program of its own there.
            let pid = pid.as_u32();
            if pid == 0 {
                continue;
            }
            let key = (pid, process.start_time());
            let total = process.accumulated_cpu_time();
            let cpu = before
                .get(&key)
                .map(|was| (total.saturating_sub(*was) as f64 * 100.0 / gone.max(1.0)) as f32);
            ran.insert(key, total);
            let id = process.user_id();
            let user = match id.and_then(|id| self.users.get_user_by_id(id)) {
                Some(user) => user.name().to_string(),
                // This one's own may be an account of a company's, which this
                // computer's list does not have.
                None if id.is_some() && id == own => std::env::var(USER).unwrap_or_default(),
                None => String::new(),
            };
            programs.push(Program {
                pid,
                name: process.name().to_string_lossy().into(),
                user,
                cpu,
                memory: process.memory(),
            });
        }
        self.before = (ran, Instant::now());
        programs
    }
}

/// The busiest of `programs`, by processor and by memory, of those whose
/// name holds `find`.
fn list_of(programs: &[Program], find: &str) -> String {
    let mut found: Vec<&Program> = programs
        .iter()
        .filter(|program| find.is_empty() || program.name.to_lowercase().contains(find))
        .collect();
    let mut text = format!("@p {} {}\n", found.len(), programs.len());
    let mut told = HashSet::new();
    let mut tell = |found: &[&Program]| {
        for program in found
            .iter()
            .take(TOP)
            .filter(|program| told.insert(program.pid))
        {
            // A user's name is one column, so its spaces are the kind that
            // breaks none; the program's is the rest of the line.
            let user = one_line(&program.user).replace(' ', "\u{a0}");
            let _ = writeln!(
                text,
                "{} {:.1} {} {} {}",
                program.pid,
                program.cpu.unwrap_or(-1.0),
                program.memory / 1024,
                if user.is_empty() { "?" } else { &user },
                one_line(&program.name)
            );
        }
    };
    let cpu = |program: &Program| program.cpu.unwrap_or(-1.0);
    found.sort_by(|a, b| cpu(b).total_cmp(&cpu(a)));
    tell(&found);
    found.sort_by_key(|program| std::cmp::Reverse(program.memory));
    tell(&found);
    text.push_str("@e\n");
    text
}

/// Each processor's times, from the system's answer: for each, how long it
/// was idle, in the system (idle or not) and in programs, in units of
/// 100 ns, then three numbers of no use here.
fn read_processor_times(answer: &[u8]) -> Vec<Times> {
    const ONE: usize = 48;
    answer
        .chunks_exact(ONE)
        .map(|one| {
            let at = |n: usize| u64::from_ne_bytes(one[n * 8..][..8].try_into().unwrap());
            let (idle, system, user) = (at(0), at(1), at(2));
            Times {
                user,
                system: system.saturating_sub(idle),
                idle,
            }
        })
        .collect()
}

/// How many pages the page files hold and how many are in use, from the
/// system's answer: for each file how far on the next is (0 for the last),
/// its size, its use and its most use, then its name.
fn read_page_files(answer: &[u8]) -> (u64, u64) {
    let (mut size, mut used, mut at) = (0, 0, 0);
    while let Some(one) = answer.get(at..).filter(|one| one.len() >= 12) {
        let number = |n: usize| u32::from_ne_bytes(one[n * 4..][..4].try_into().unwrap());
        size += u64::from(number(1));
        used += u64::from(number(2));
        match number(0) {
            0 => break,
            next => at += next as usize,
        }
    }
    (size, used)
}

/// What Windows is asked itself; elsewhere there is only what the library
/// says, which the checks of this run with.
#[cfg(windows)]
fn uptime() -> Option<f64> {
    Some(os::milliseconds_up() as f64 / 1000.0)
}

#[cfg(windows)]
fn processor_times() -> Option<Vec<Times>> {
    let each = read_processor_times(&os::processor_performance()?);
    (!each.is_empty()).then_some(each)
}

#[cfg(windows)]
fn file_cache() -> Option<u64> {
    let (page, cached) = os::page_size_and_cached_pages()?;
    Some(page * cached)
}

#[cfg(windows)]
fn page_files() -> Option<(u64, u64)> {
    let (page, _) = os::page_size_and_cached_pages()?;
    let (size, used) = read_page_files(&os::page_files()?);
    Some((page * size, page * used))
}

fn interface_info(text: &mut String, mut interfaces: Vec<Interface>) {
    interfaces.sort_by(|a, b| a.name.cmp(&b.name));
    for interface in interfaces {
        let name = one_line(&interface.name);
        if interface.hardware {
            let _ = writeln!(text, "@nic {name}");
        }
        let mut addresses = interface.addresses;
        addresses.sort();
        for (ip, prefix) in addresses {
            if prefix <= 32 && !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified() {
                let _ = writeln!(text, "@addr {ip}/{prefix} {name}");
            }
        }
    }
}

fn interface_counters(text: &mut String, mut interfaces: Vec<Interface>) {
    text.push_str("@f /proc/net/dev\n");
    interfaces.sort_by(|a, b| a.name.cmp(&b.name));
    for interface in interfaces {
        let _ = writeln!(
            text,
            "{}: {} 0 0 0 0 0 0 0 {} 0 0 0 0 0 0 0",
            one_line(&interface.name),
            interface.received,
            interface.transmitted
        );
    }
}

/// The version as Windows writes it: the library gives its build alone.
#[cfg(windows)]
fn kernel() -> Option<String> {
    System::kernel_version()
        .ok()
        .map(|build| format!("10.0.{build}"))
}

#[cfg(not(windows))]
fn uptime() -> Option<f64> {
    None
}

#[cfg(not(windows))]
fn processor_times() -> Option<Vec<Times>> {
    None
}

#[cfg(not(windows))]
fn file_cache() -> Option<u64> {
    None
}

#[cfg(not(windows))]
fn page_files() -> Option<(u64, u64)> {
    None
}

#[cfg(not(windows))]
fn kernel() -> Option<String> {
    System::kernel_version().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(ask: impl FnOnce(&mut Vec<u8>) -> anyhow::Result<()>) -> Vec<String> {
        let mut out = vec![];
        ask(&mut out).unwrap();
        String::from_utf8(out)
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The numbers of the line of `lines` that starts with `head`.
    fn numbers(lines: &[String], head: &str) -> Vec<u64> {
        let line = lines
            .iter()
            .find(|line| line.starts_with(head))
            .expect(head);
        line[head.len()..]
            .split_whitespace()
            .filter_map(|n| n.parse().ok())
            .collect()
    }

    #[test]
    fn vpn_counters_and_addresses_are_reported_separately_from_hardware() {
        let interfaces = || {
            vec![
                Interface {
                    name: "Wintun VPN".into(),
                    hardware: false,
                    received: 123,
                    transmitted: 456,
                    addresses: vec![([10, 1, 2, 3].into(), 24)],
                },
                Interface {
                    name: "Ethernet".into(),
                    hardware: true,
                    received: 789,
                    transmitted: 1000,
                    addresses: vec![],
                },
            ]
        };
        let mut text = String::new();
        interface_info(&mut text, interfaces());
        interface_counters(&mut text, interfaces());
        assert!(text.contains("@addr 10.1.2.3/24 Wintun VPN\n"));
        assert!(text.contains("@nic Ethernet\n"));
        assert!(!text.contains("@nic Wintun"));
        assert!(text.contains("Wintun VPN: 123 0 0 0 0 0 0 0 456 "));
    }

    #[test]
    fn this_computer_is_told_in_whole_samples() {
        let lines = run(|out| stats(1, 2, out));
        assert_eq!(lines[0], format!("@{}", std::env::consts::OS));
        for tag in ["@host ", "@kernel ", "@arch ", "@os "] {
            assert_eq!(
                lines.iter().filter(|line| line.starts_with(tag)).count(),
                1,
                "{}",
                tag
            );
        }
        let first = lines.iter().position(|line| line == "@t").unwrap();
        let samples: Vec<&[String]> = lines[first..].split(|line| line == "@e").collect();
        assert_eq!(samples.len(), 3, "two samples and nothing after them");
        assert!(samples[2].is_empty());
        for sample in &samples[..2] {
            assert_eq!(sample[0], "@t");
            assert!(sample[2].parse::<f64>().unwrap() > 0.0, "{}", sample[2]);
            let cpu = numbers(sample, "cpu ");
            assert_eq!(cpu.len(), 8);
            let each: u64 = (0..)
                .map_while(|n| {
                    let head = format!("cpu{n} ");
                    sample
                        .iter()
                        .any(|line| line.starts_with(&head))
                        .then(|| numbers(sample, &head)[3])
                })
                .sum();
            assert_eq!(cpu[3], each, "the whole is what its processors are");
            let [total, available] =
                ["MemTotal:", "MemAvailable:"].map(|head| numbers(sample, head)[0]);
            assert!(available > 0 && available < total);
        }
        // Time went by for the processors between the two.
        let time = |sample: &[String]| numbers(sample, "cpu ").iter().sum::<u64>();
        assert!(time(samples[1]) > time(samples[0]));
        // The disks' room is told with the first, not with each.
        assert!(samples[0].iter().any(|line| line == "@df"));
        assert!(!samples[1].iter().any(|line| line == "@df"));
    }

    #[test]
    fn a_list_holds_the_programs_searched_for_and_ends() {
        let lines = run(|out| processes(1, 1, Some("THINKTERM"), out));
        let counts = numbers(&lines, "@p ");
        assert!(counts[0] >= 1 && counts[0] <= counts[1], "{:?}", lines);
        let me = format!("{} ", std::process::id());
        assert!(
            lines.iter().any(|line| line.starts_with(&me)),
            "{:?}",
            lines
        );
        assert_eq!(lines.last().map(String::as_str), Some("@e"));
        assert_eq!(lines.iter().filter(|line| line.starts_with('@')).count(), 2);
    }

    #[test]
    fn this_program_is_among_those_that_run() {
        let me = std::process::id();
        let mut programs = Programs::new().unwrap();
        let first = programs.read();
        let mine = |programs: &[Program]| programs.iter().find(|p| p.pid == me).cloned().unwrap();
        assert_eq!(
            mine(&first).cpu,
            None,
            "its use is not known at first sight"
        );
        // Busy for longer than the clock's own steps.
        let until = Instant::now() + Duration::from_millis(400);
        while Instant::now() < until {
            std::hint::black_box(0);
        }
        let now = mine(&programs.read());
        assert!(now.cpu.unwrap() > 20.0, "{:?}", now);
        assert!(now.memory > 1 << 20, "{:?}", now);
        assert!(!now.name.is_empty());
    }

    #[test]
    fn a_list_holds_the_busiest_by_processor_and_by_memory_once_each() {
        let mut programs: Vec<Program> = (1..=100u32)
            .map(|pid| Program {
                pid,
                name: format!("App {}.exe", pid),
                user: "NETWORK SERVICE".into(),
                cpu: Some(pid as f32 / 10.0),
                memory: u64::from(101 - pid) * 1024,
            })
            .collect();
        programs[0].cpu = None;
        programs[0].user = String::new();
        let list = list_of(&programs, "");
        let lines: Vec<&str> = list.lines().collect();
        assert_eq!(lines[0], "@p 100 100");
        assert_eq!(lines[1], "100 10.0 1 NETWORK\u{a0}SERVICE App 100.exe");
        assert_eq!(lines.len(), 1 + 2 * TOP + 1);
        assert_eq!(lines[1 + TOP], "1 -1.0 100 ? App 1.exe");
        assert_eq!(*lines.last().unwrap(), "@e");
        // One that is busiest by both is told once.
        let few = list_of(&programs[..3], "");
        assert_eq!(few.lines().count(), 1 + 3 + 1, "{}", few);
        // A search counts what it finds of all there are.
        let found = list_of(&programs, "pp 10");
        assert_eq!(found.lines().next(), Some("@p 2 100"));
        assert_eq!(list_of(&programs, "no such"), "@p 0 100\n@e\n");
    }

    #[test]
    fn processor_times_are_read_as_windows_lays_them_out() {
        let one = |idle: u64, system: u64, user: u64| -> Vec<u8> {
            [idle, system, user, 7, 8, 9]
                .iter()
                .flat_map(|n| n.to_ne_bytes())
                .collect()
        };
        let mut answer = one(70, 100, 30);
        answer.extend(one(5, 5, 0));
        assert_eq!(
            read_processor_times(&answer),
            [
                Times {
                    user: 30,
                    system: 30,
                    idle: 70
                },
                Times {
                    user: 0,
                    system: 0,
                    idle: 5
                },
            ]
        );
        answer.truncate(60);
        assert_eq!(read_processor_times(&answer).len(), 1, "half a one is none");
        assert!(read_processor_times(&[]).is_empty());
    }

    #[test]
    fn page_files_are_added_up_and_a_bad_answer_ends() {
        let one = |next: u32, size: u32, used: u32| -> Vec<u8> {
            let mut one: Vec<u8> = [next, size, used, 99]
                .iter()
                .flat_map(|n| n.to_ne_bytes())
                .collect();
            one.extend([0; 16]);
            one
        };
        let mut answer = one(32, 1000, 10);
        answer.extend(one(0, 500, 5));
        assert_eq!(read_page_files(&answer), (1500, 15));
        assert_eq!(
            read_page_files(&one(4096, 1000, 10)),
            (1000, 10),
            "past the end"
        );
        assert_eq!(read_page_files(&[]), (0, 0), "no page file");
    }

    #[test]
    fn a_program_on_a_card_is_named_without_its_path() {
        for (line, told) in [
            (
                "GPU-1, 42, 512, C:\\Program Files\\App, x\\app.exe",
                Some("GPU-1, 42, 512, app.exe"),
            ),
            (
                "GPU-1, 42, [N/A], /usr/bin/app",
                Some("GPU-1, 42, [N/A], app"),
            ),
            ("GPU-1, 42, 512, app", Some("GPU-1, 42, 512, app")),
            ("No devices were found", None),
        ] {
            assert_eq!(without_path(line).as_deref(), told, "{}", line);
        }
        let said = "| NVIDIA-SMI 551.23   Driver Version: 551.23   CUDA Version: 12.4     |";
        assert_eq!(cuda_version(said).as_deref(), Some("12.4"));
        assert_eq!(cuda_version("nothing"), None);
    }
}
