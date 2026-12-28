//! Server status: what the host is doing -- its processors, memory,
//! network, disks, sensors and busiest programs -- read over the
//! connection's own ssh session, on channels beside the protocol's.
//!
//! Nothing is installed on the host and nothing runs there unless a page
//! asks: a page on show has one channel run a read-only `/bin/sh` script
//! that prints what the system's own files and tools say every few
//! seconds, and the process list a second one while it is on show. The
//! script ends by itself after about a minute (`LIFETIME`), and the
//! network thread starts it again while the page still wants it: a phone
//! that went away without a word leaves nothing running on the host for
//! longer than that, however long the host takes to see the connection
//! gone. Back in the app the charts run for one more minute. Only their
//! rolling history stays in memory after that, at most an hour.
//!
//! Linux reads `/proc` and `/sys`; macOS `sysctl`, `vm_stat`, `netstat`,
//! `iostat` and `ps`. A Windows computer has no `sh`: its ThinkTerm is
//! asked (`thinkterm host stats`), and says what Windows does in `/proc`'s
//! words. Programs are shown by their names only, never their arguments.

use crate::cli::Cli;
use crate::link::SshLink;
use crate::Notify;
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};
use thinkterm_proto::host::{quote_line, word};

const KEEP_SAMPLING: Duration = Duration::from_secs(60);

/// How far back the load chart reaches, and how far apart its points are.
const LONG_SECS: f32 = 3600.0;
const LONG_STEP: f32 = 10.0;

/// The seconds between samples a page may ask for.
const DEFAULT_INTERVAL: u32 = 5;
pub const INTERVALS: [u32; 3] = [3, DEFAULT_INTERVAL, 7];
/// About how long one run of a script lasts before it ends by itself.
const LIFETIME: u32 = 60;
/// How far back the charts reach: about 90 samples, at most 5 minutes
/// (the apps' own window), and a sample more so the line meets the edge.
fn history_secs(interval: u32) -> f32 {
    (interval * 90).min(300) as f32 + interval as f32
}
/// The most of a search a script is given.
const QUERY_MAX: usize = 64;
/// How many of the busiest programs, by processor and by memory, a
/// process list holds (a search, as many of those that match).
const TOP: u32 = 30;
pub(crate) const MAX_PROCESS_ROWS: usize = TOP as usize * 2;
/// The most sensors, addresses and interfaces taken in of a host, each: more
/// than any has, and an end for one that goes on listing them.
const LISTED: usize = 1024;
/// The most processors taken in of a host: as many as Windows runs on,
/// more than nearly any machine has, and few enough for both apps to draw
/// a row for each. A Mac's count beyond it is none a system gives, and is
/// taken for none.
const CORES: usize = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SampleKind {
    Stats,
    Processes,
}

/// What one of the page's channels has the host print.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Watch {
    Stats {
        interval: u32,
    },
    Processes {
        interval: u32,
        query: String,
    },
    /// A test's own command, taken for the stats'.
    #[cfg(test)]
    Command(String),
}

impl Watch {
    pub(crate) fn kind(&self) -> SampleKind {
        match self {
            Self::Processes { .. } => SampleKind::Processes,
            _ => SampleKind::Stats,
        }
    }

    /// The command that has it printed, by a host whose ThinkTerm is `cli`.
    pub(crate) fn command(&self, cli: Option<&Cli>) -> String {
        match self {
            Self::Stats { interval } => stats_command(cli, *interval),
            Self::Processes { interval, query } => processes_command(cli, *interval, query),
            #[cfg(test)]
            Self::Command(command) => command.clone(),
        }
    }
}

fn interval_of(asked: u32) -> u32 {
    INTERVALS.iter().copied().min_by_key(|i| i.abs_diff(asked)).unwrap_or(DEFAULT_INTERVAL)
}

/// How many samples one run takes: about `LIFETIME` seconds' worth.
fn samples_per_run(interval: u32) -> u32 {
    LIFETIME.div_ceil(interval).max(2)
}

/// A script as one line for `/bin/sh -c`, whatever the login shell is: its
/// lines joined with a space, each ending its own statement where it must.
/// No newline is left in it: csh refuses one even between quotes.
fn one_line(script: &str) -> String {
    script.lines().map(str::trim).filter(|line| !line.is_empty()).collect::<Vec<_>>().join(" ")
}

/// What runs the stats: `$1` seconds between samples, `$2` samples.
const STATS: &str = r#"
iv=$1; n=$2; i=0; PATH=$PATH:/usr/sbin:/sbin; export PATH;
case $(uname -s) in
Linux)
echo @linux;
echo "@host $(uname -n)";
echo "@kernel $(uname -r)";
echo "@arch $(uname -m)";
awk -F= '$1=="PRETTY_NAME"{print "@os " $2} $1=="ID"{gsub(/"/, "", $2); print "@osid " $2}' /etc/os-release 2>/dev/null;
ip -o -4 addr show scope global 2>/dev/null | awk '{print "@ip " $2 " " $4}';
awk -F': *' '/^model name/{m=$2} /^Model/{if(p=="")p=$2} /^Hardware/{if(h=="")h=$2} END{if(m=="")m=p; if(m=="")m=h; if(m!="")print "@cpu " m}' /proc/cpuinfo 2>/dev/null;
c=; [ -e /.dockerenv ] && c=docker; [ -e /run/.containerenv ] && c=podman;
if [ -z "$c" ] && [ -r /run/systemd/container ]; then c=$(cat /run/systemd/container); fi;
if [ -z "$c" ] && [ -d /proc/vz ] && [ ! -d /proc/bc ]; then c=openvz; fi;
cg=;
if [ -n "$c" ]; then echo "@container $c";
if [ -r /sys/fs/cgroup/memory.max ]; then
for f in /sys/fs/cgroup/memory.max /sys/fs/cgroup/memory.current /sys/fs/cgroup/memory.stat; do [ -r "$f" ] && cg="$cg $f"; done;
[ -r /sys/fs/cgroup/cpu.max ] && echo "@cpumax $(cat /sys/fs/cgroup/cpu.max)";
else
for f in /sys/fs/cgroup/memory/memory.limit_in_bytes /sys/fs/cgroup/memory/memory.usage_in_bytes /sys/fs/cgroup/memory/memory.stat; do [ -r "$f" ] && cg="$cg $f"; done;
[ -r /sys/fs/cgroup/cpu/cpu.cfs_quota_us ] && echo "@cpumax $(cat /sys/fs/cgroup/cpu/cpu.cfs_quota_us) $(cat /sys/fs/cgroup/cpu/cpu.cfs_period_us 2>/dev/null)";
fi;
fi;
nics=; for d in /sys/class/net/*; do [ -e "$d/device" ] && nics="$nics ${d##*/}"; done; echo "@nics$nics";
disks=; for d in /sys/block/*; do [ -e "$d/device" ] && disks="$disks ${d##*/}"; done; echo "@disks$disks";
hw=; for d in /sys/class/hwmon/hwmon*; do if [ -r "$d/temp1_input" ]; then hw="$hw $d/temp1_input"; echo "@sensor $d/temp1_input $(cat "$d/name" 2>/dev/null)"; fi; done;
if [ -z "$hw" ]; then for d in /sys/class/thermal/thermal_zone*; do if [ -r "$d/temp" ]; then hw="$hw $d/temp"; echo "@sensor $d/temp $(cat "$d/type" 2>/dev/null)"; fi; done; fi;
g=; command -v nvidia-smi >/dev/null 2>&1 && g=1;
if [ -n "$g" ]; then echo "@gpudriver $(nvidia-smi --query-gpu=driver_version --format=csv,noheader 2>/dev/null | head -n 1)"; echo "@cuda $(nvidia-smi 2>/dev/null | awk -F'CUDA Version: ' 'NF>1{split($2, a, " "); print a[1]; exit}')"; fi;
dl=-l; df -kPl / >/dev/null 2>&1 || dl=;
while [ "$i" -lt "$n" ]; do
echo @t;
awk -v d=" $disks " 'FNR==1{print "@f " FILENAME} FILENAME=="/proc/stat"{if($1 ~ /^cpu/)print; next} FILENAME=="/proc/meminfo"{if($1 ~ /^(MemTotal|MemFree|MemAvailable|Buffers|Cached|SReclaimable|Shmem|SwapTotal|SwapFree):$/)print; next} FILENAME=="/proc/diskstats"{if(index(d, " " $3 " "))print; next} FILENAME=="/proc/net/dev"{if(FNR>2)print; next} FILENAME ~ /memory[.]stat$/{if($1=="inactive_file" || $1=="total_inactive_file")print; next} {print}' /proc/uptime /proc/loadavg /proc/stat /proc/meminfo /proc/net/dev /proc/diskstats $hw $cg 2>/dev/null;
if [ -n "$g" ]; then echo @gpu; nvidia-smi --query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu,fan.speed,power.draw,power.limit,uuid --format=csv,noheader,nounits 2>/dev/null;
if [ $((i % 5)) -eq 0 ]; then echo @gpuapps; nvidia-smi --query-compute-apps=gpu_uuid,pid,used_memory,process_name --format=csv,noheader,nounits 2>/dev/null | awk -F', ' '{n=$4; sub(".*/", "", n); print $1 ", " $2 ", " $3 ", " n}'; fi; fi;
if [ $((i % 5)) -eq 0 ]; then echo @df; df -kP $dl 2>/dev/null | awk 'NR>1 && index($1, "/")>0 && substr($1, 1, 9)!="/dev/loop"'; fi;
echo @e;
i=$((i+1)); sleep "$iv";
done;;
Darwin)
echo @macos;
echo "@osid macos";
echo "@host $(uname -n)";
echo "@kernel $(uname -r)";
echo "@arch $(uname -m)";
echo "@os $(sw_vers -productName 2>/dev/null) $(sw_vers -productVersion 2>/dev/null)";
echo "@cpu $(sysctl -n machdep.cpu.brand_string 2>/dev/null)";
echo "@ncpu $(sysctl -n hw.ncpu 2>/dev/null)";
echo "@memsize $(sysctl -n hw.memsize 2>/dev/null)";
echo "@boot $(sysctl -n kern.boottime 2>/dev/null | awk -F'[ ,]+' '{print $4}')";
ifconfig 2>/dev/null | awk '/^[a-z]/{i=$1; sub(/:$/, "", i)} $1=="inet" && $2!="127.0.0.1"{print "@ip " i " " $2 " " $4}';
while [ "$i" -lt "$n" ]; do
echo @t;
echo "@now $(date +%s)";
echo "@load $(sysctl -n vm.loadavg 2>/dev/null)";
echo "@swap $(sysctl -n vm.swapusage 2>/dev/null)";
echo @vm; vm_stat 2>/dev/null;
echo @net; netstat -ibn 2>/dev/null | awk 'substr($3, 1, 5)=="<Link"';
if [ $((i % 5)) -eq 0 ]; then echo @df; df -kPl 2>/dev/null | awk 'NR>1 && index($1, "/")>0'; fi;
echo @io; iostat -n 4 -c 2 -w "$iv" 2>/dev/null | tail -n 1;
echo @e;
i=$((i+1));
done;;
*) echo "@unsupported $(uname -s)";;
esac
"#;

/// Picks a process list out of the programs read: the `k` busiest by
/// processor and by memory, of those whose name holds the search.
/// `C[j]`, `R[j]`, `N[j]`, `P[j]`, `W[j]` for `j` in `1..m` are each
/// program's processor share, resident kilobytes, name, id and user.
const PROCS_SHOW: &str = r#"
function show(j, x, b, r, cnt) {
cnt=0; split("", U); split("", X); split("", Y);
for(j=1; j<=m; j++) if(q=="" || index(tolower(N[j]), q)>0) { cnt++; U[cnt]=j; }
for(r=0; r<k; r++) { b=0; for(j=1; j<=cnt; j++) { x=U[j]; if(!(x in X) && (b==0 || C[x]>C[b])) b=x; } if(b==0) break; X[b]=1; }
for(r=0; r<k; r++) { b=0; for(j=1; j<=cnt; j++) { x=U[j]; if(!(x in Y) && (b==0 || R[x]>R[b])) b=x; } if(b==0) break; Y[b]=1; }
print "@p " cnt " " m;
for(x in X) printf "%s %.1f %d %s %s\n", P[x], C[x], R[x], W[x], N[x];
for(x in Y) if(!(x in X)) printf "%s %.1f %d %s %s\n", P[x], C[x], R[x], W[x], N[x];
print "@e"; fflush();
}
"#;

/// The programs from `/proc/<pid>/stat`, each sample's lines between `@s`
/// and `@e` with `/proc/uptime` first and `ls -ln /proc` (whose folder
/// each is, by user id) after it: a program's share of a processor is
/// the time it ran since the sample before over the time between them, a
/// program known by its id and start time, so an id used again is not
/// taken for the program before. Users are named from /etc/passwd, or
/// go by their number.
const PROCS_LINUX: &str = r#"
BEGIN { q=tolower(ENVIRON["Q"]); while ((getline pw < "/etc/passwd") > 0) { split(pw, a, ":"); UN[a[3]]=a[1]; } }
$0=="@s" { t=-1; m=0; split("", OWN); next; }
$0=="@e" { dt=t-pt; split("", NT);
for(j=1; j<=m; j++) { key=P[j] "/" S[j]; NT[key]=T[j]; C[j]=-1; if(pt>0 && dt>0 && (key in PT)) C[j]=(T[j]-PT[key])/hz/dt*100; }
split("", PT); for(key in NT) PT[key]=NT[key];
if(pt>0) show(); pt=t; next; }
t<0 { t=$1; next; }
$1 ~ /^d/ && NF>=8 { if($NF ~ /^[0-9]+$/) OWN[$NF]=$3; next; }
$1 !~ /^[0-9]+$/ { next; }
{ if(match($0, /.*[)]/)==0) next; o=index($0, "(");
m++; P[m]=$1; N[m]=substr($0, o+1, RLENGTH-o-1);
u=($1 in OWN) ? OWN[$1] : "?"; W[m]=(u in UN) ? UN[u] : u;
split(substr($0, RLENGTH+2), f, " "); T[m]=f[12]+f[13]; S[m]=f[20]; R[m]=f[22]*pg/1024; }
"#;

/// `ps`'s lines between `@s` and `@e`: its share of a processor is the
/// system's own, an average over the last moments.
const PROCS_MAC: &str = r#"
BEGIN { q=tolower(ENVIRON["Q"]); }
$0=="@s" { m=0; next; }
$0=="@e" { show(); next; }
$1 !~ /^[0-9]+$/ { next; }
{ m++; P[m]=$1; c=$2; gsub(",", ".", c); C[m]=c+0; R[m]=$3+0; W[m]=$4; nm=$0; sub(/^ *[0-9]+ +[0-9.,]+ +[0-9]+ +[^ ]+ +/, "", nm); N[m]=nm; }
"#;

/// What runs the process list: `$1` seconds between samples, `$2`
/// samples, `$3` the search (handed to awk in the environment, never as
/// its program).
const PROCS: &str = r#"
iv=$1; n=$2; Q=$3; i=0;
if [ -n "$LC_ALL" ]; then LANG=$LC_ALL; LC_CTYPE=$LC_ALL; LC_COLLATE=$LC_ALL; export LANG LC_CTYPE LC_COLLATE; unset LC_ALL; fi;
LC_NUMERIC=C; export Q LC_NUMERIC;
case $(uname -s) in
Linux)
hz=$(getconf CLK_TCK 2>/dev/null); [ -n "$hz" ] || hz=100;
pg=$(getconf PAGESIZE 2>/dev/null); [ -n "$pg" ] || pg=4096;
while [ "$i" -le "$n" ]; do echo @s; cat /proc/uptime; ls -ln /proc 2>/dev/null; cat /proc/[0-9]*/stat 2>/dev/null; echo @e; if [ "$i" -eq 0 ]; then sleep 1; else sleep "$iv"; fi; i=$((i+1)); done | awk -v hz="$hz" -v pg="$pg" -v k=TOP 'LINUX SHOW';;
Darwin)
while [ "$i" -lt "$n" ]; do echo @s; ps -Aco pid=,%cpu=,rss=,user=,comm= 2>/dev/null; echo @e; i=$((i+1)); sleep "$iv"; done | awk -v k=TOP 'MAC SHOW';;
*) echo "@unsupported $(uname -s)";;
esac
"#;

/// The command that has the host print its stats every `interval`
/// seconds for about a minute.
fn stats_command(cli: Option<&Cli>, interval: u32) -> String {
    let interval = interval_of(interval);
    let samples = samples_per_run(interval);
    if let Some(cli @ Cli::Named) = cli {
        return cli.run(&format!(
            "host stats --interval {interval} --samples {samples}"
        ));
    }
    format!(
        "/bin/sh -c {} sh {interval} {samples}",
        quote_line(&one_line(STATS))
    )
}

/// The command that has the host print its busiest programs every
/// `interval` seconds for about a minute, those whose names hold `query`
/// when there is one.
fn processes_command(cli: Option<&Cli>, interval: u32, query: &str) -> String {
    let interval = interval_of(interval);
    let samples = samples_per_run(interval);
    let query = clean_query(query);
    if let Some(cli @ Cli::Named) = cli {
        let command = cli.run(&format!(
            "host processes --interval {interval} --samples {samples}"
        ));
        return match query.is_empty() {
            true => command,
            false => format!("{command} --find {}", word(&query)),
        };
    }
    let script = one_line(PROCS)
        .replace("k=TOP", &format!("k={TOP}"))
        .replace("LINUX SHOW", &one_line(&format!("{PROCS_LINUX}{PROCS_SHOW}")))
        .replace("MAC SHOW", &one_line(&format!("{PROCS_MAC}{PROCS_SHOW}")));
    format!(
        "/bin/sh -c {} sh {interval} {samples} {}",
        quote_line(&script),
        quote_line(&query)
    )
}

/// A search as a script is given it: printable, short, lower case, and
/// without a backslash or a single quote, which fish reads even inside
/// the single quotes the search is passed in.
fn clean_query(query: &str) -> String {
    query
        .chars()
        .filter(|c| !c.is_control() && *c != '\\' && *c != '\'')
        .take(QUERY_MAX)
        .collect::<String>()
        .trim()
        .to_lowercase()
}

// ---------------------------------------------------------------------
// What the page is shown.

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct System {
    /// "linux", "macos" or "windows".
    pub kind: String,
    pub host: String,
    pub os: String,
    pub kernel: String,
    pub arch: String,
    pub cpu_model: String,
    /// Logical processors.
    pub cores: u32,
    /// What it runs in, when it is a container ("docker", "lxc"...): its
    /// numbers may be the machine's under it.
    pub container: Option<String>,
    /// The processors a container may use, when it is held to fewer.
    pub cpu_limit: Option<f32>,
    /// The system's own name for itself ("ubuntu", "debian", "macos"...),
    /// for its mark.
    pub os_id: String,
    /// NVIDIA's driver and the CUDA version it supports, where there is one.
    pub gpu_driver: Option<String>,
    pub cuda: Option<String>,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Cpu {
    /// Percent of all processors, busy.
    pub total: f32,
    pub user: f32,
    pub system: f32,
    pub nice: Option<f32>,
    pub iowait: Option<f32>,
    pub steal: Option<f32>,
    /// Each processor's percent of time in user, system, nice, I/O wait
    /// and steal, in that order; none where the system does not say.
    pub cores: Vec<[f32; 5]>,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Memory {
    pub total: u64,
    pub used: u64,
    /// What the system keeps of files and gives back when asked.
    pub cache: u64,
    pub free: u64,
    pub swap_total: u64,
    pub swap_used: u64,
    /// The numbers are a container's limit and use, not the machine's.
    pub limited: bool,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Interface {
    pub name: String,
    /// Bytes a second.
    pub rx: f64,
    pub tx: f64,
    /// Its IPv4 address and prefix, "10.0.0.5/24", when it has one.
    pub ip: Option<String>,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Network {
    /// Bytes a second through the machine's own interfaces.
    pub rx: f64,
    pub tx: f64,
    pub interfaces: Vec<Interface>,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Mount {
    pub path: String,
    pub used: u64,
    pub total: u64,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Disk {
    /// Bytes a second.
    pub read: f64,
    pub write: f64,
    /// The system gives reading and writing as one (macOS): `read` holds
    /// both and `write` is none.
    pub combined: bool,
    pub mounts: Vec<Mount>,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Gpu {
    pub name: String,
    pub util: Option<f32>,
    pub mem_used: Option<u64>,
    pub mem_total: Option<u64>,
    pub temp: Option<f32>,
    /// Percent of the fan's speed, and watts drawn of the most it may.
    pub fan: Option<f32>,
    pub power: Option<f32>,
    pub power_limit: Option<f32>,
    /// The programs using it, by name (never their path or arguments).
    pub processes: Vec<GpuProcess>,
    #[serde(skip)]
    uuid: String,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct GpuProcess {
    pub pid: u32,
    pub name: String,
    /// Bytes of the GPU's memory; none where the driver does not say
    /// (Windows, where the system shares it out).
    pub mem: Option<u64>,
}

#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Temp {
    pub name: String,
    pub celsius: f32,
}

/// The latest sample, worked out.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Now {
    /// This sample lacks a previous reading for rates, even if older charts remain.
    pub rates_pending: bool,
    pub uptime: Option<f64>,
    pub load: Option<[f32; 3]>,
    pub cpu: Option<Cpu>,
    pub memory: Option<Memory>,
    pub network: Option<Network>,
    pub disk: Option<Disk>,
    pub gpus: Vec<Gpu>,
    pub temps: Vec<Temp>,
}

/// The rate charts: `t` in seconds since the page asked (`started_ms`),
/// the rest bytes a second, one per `t`.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct History {
    /// The first sample's number. Samples are counted from the page's
    /// start, so each keeps its number as older ones go, and a chart can
    /// put a fixed count of them in a bar however far apart they came.
    pub first: u64,
    pub t: Vec<f32>,
    pub rx: Vec<f32>,
    pub tx: Vec<f32>,
    pub read: Vec<f32>,
    pub write: Vec<f32>,
    /// Each GPU's chart, in `Now.gpus`' order.
    pub gpus: Vec<GpuHistory>,
}

/// A GPU's use and how full its memory is, in percent, one per `t`; none
/// where the card did not say, or had not been seen yet.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct GpuHistory {
    pub util: Vec<Option<f32>>,
    pub mem: Vec<Option<f32>>,
}

/// The load chart: a point every `LONG_STEP` seconds for up to an hour.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct LoadHistory {
    pub t: Vec<f32>,
    pub one: Vec<f32>,
    pub five: Vec<f32>,
    pub fifteen: Vec<f32>,
}

/// What the page shows, published as "monitor".
#[derive(Serialize, Clone, Debug, Default)]
pub struct Snapshot {
    pub revision: u64,
    /// "waiting" (no connection yet), "starting", "live", "unsupported",
    /// "failed", "disconnected".
    pub state: &'static str,
    pub reason: Option<String>,
    pub interval: u32,
    pub latency_ms: Option<u32>,
    pub system: Option<System>,
    pub now: Option<Now>,
    pub history: History,
    pub load_history: LoadHistory,
    /// When `t` was 0, in milliseconds since 1970 by the phone's clock:
    /// the charts' times of day.
    pub started_ms: u64,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Process {
    pub pid: u32,
    pub name: String,
    /// Who runs it: a user's name, or their number when the system has no
    /// name for it.
    pub user: String,
    /// Percent of one processor; none for a program first seen this
    /// sample.
    pub cpu: Option<f32>,
    /// Resident bytes.
    pub mem: u64,
}

/// The process list, published as "monitor_processes".
#[derive(Serialize, Clone, Debug, Default)]
pub struct Processes {
    pub revision: u64,
    pub state: &'static str,
    pub reason: Option<String>,
    pub query: String,
    /// Programs that match the search, of `total` running.
    pub matched: u32,
    pub total: u32,
    pub rows: Vec<Process>,
}

// ---------------------------------------------------------------------
// Reading the stats.

/// A processor line of `/proc/stat`, the times summed as the kernel
/// counts them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct CpuTimes {
    user: u64,
    nice: u64,
    system: u64,
    idle: u64,
    iowait: u64,
    steal: u64,
    total: u64,
}

impl CpuTimes {
    fn parse(fields: &[&str]) -> Option<Self> {
        let n: Vec<u64> = fields.iter().map(|f| f.parse().ok()).collect::<Option<_>>()?;
        if n.len() < 4 {
            return None;
        }
        let at = |i: usize| n.get(i).copied().unwrap_or(0);
        // guest and guest_nice are in user and nice already.
        let total = n.iter().take(8).sum();
        Some(Self {
            user: at(0),
            nice: at(1),
            system: at(2) + at(5) + at(6),
            idle: at(3),
            iowait: at(4),
            steal: at(7),
            total,
        })
    }
}

/// What a sample said, before it is set against the one before.
#[derive(Clone, Debug, Default)]
struct Raw {
    /// Seconds since the host started, from the host's clock (Linux,
    /// Windows) or worked out from its start (macOS).
    uptime: Option<f64>,
    load: Option<[f32; 3]>,
    cpus: Vec<(String, CpuTimes)>,
    /// Kilobytes, as `/proc/meminfo` has them.
    meminfo: HashMap<String, u64>,
    net: Vec<(String, u64, u64)>,
    /// Sectors read and written.
    disks: Vec<(String, u64, u64)>,
    temps: Vec<(String, f32)>,
    gpus: Vec<Gpu>,
    /// The programs on each GPU, by its uuid, when this sample read them.
    gpu_apps: Option<Vec<(String, GpuProcess)>>,
    /// Each file system's device and where it is mounted.
    mounts: Option<Vec<(String, Mount)>>,
    cgroup: HashMap<String, String>,
    cgroup_inactive: Option<u64>,
    // macOS
    now: Option<f64>,
    swap: Option<(u64, u64)>,
    vm: HashMap<String, u64>,
    page: u64,
    io: Option<(Cpu, f64)>,
}

/// Where a sample's line goes.
#[derive(Clone, Debug, PartialEq)]
enum Section {
    None,
    File(String),
    Gpu,
    GpuApps,
    Df,
    Vm,
    Net,
    Io,
}

/// Turns what the stats script prints into what the page shows, and keeps
/// the charts.
pub struct Stats {
    interval: u32,
    started: Instant,
    system: System,
    nics: Vec<String>,
    disks: Vec<String>,
    /// Each sensor's file, and what its chip is called.
    sensors: Vec<(String, String)>,
    boot: Option<f64>,
    /// The machine's memory, as macOS gives it once.
    memsize: Option<u64>,
    unsupported: Option<String>,
    in_sample: bool,
    section: Section,
    raw: Raw,
    /// The sample before, and when it came.
    before: Option<(Raw, Instant)>,
    mounts: Vec<Mount>,
    /// Each interface's IPv4 address and prefix.
    ips: Vec<(String, String)>,
    /// The programs on the GPUs, as last read.
    gpu_apps: Vec<(String, GpuProcess)>,
    now: Option<Now>,
    history: VecDeque<(f32, [f32; 4])>,
    /// Each GPU's use and memory share at the last of `history`'s samples,
    /// by the GPU's id (`gpu_id`), for as long as it has been there.
    gpu_tracks: Vec<(String, VecDeque<[Option<f32>; 2]>)>,
    /// The rate samples ever kept, the dropped ones too.
    counted: u64,
    long: VecDeque<(f32, [f32; 3])>,
    /// When the last sample was, on the charts' clock.
    clock: Option<f32>,
    started_ms: u64,
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

impl Stats {
    pub fn new(interval: u32) -> Self {
        Self {
            interval: interval_of(interval),
            started: Instant::now(),
            system: System::default(),
            nics: Vec::new(),
            disks: Vec::new(),
            sensors: Vec::new(),
            boot: None,
            memsize: None,
            unsupported: None,
            in_sample: false,
            section: Section::None,
            raw: Raw::default(),
            before: None,
            mounts: Vec::new(),
            ips: Vec::new(),
            gpu_apps: Vec::new(),
            now: None,
            history: VecDeque::new(),
            gpu_tracks: Vec::new(),
            counted: 0,
            long: VecDeque::new(),
            clock: None,
            started_ms: wall_ms(),
        }
    }

    // Instant can stand still during deep sleep. Keep its lower bound
    // if the wall clock was set back while the phone was away.
    fn elapsed(&self, at: Instant) -> f32 {
        let wall = Duration::from_millis(wall_ms().saturating_sub(self.started_ms));
        wall.max(at.saturating_duration_since(self.started)).as_secs_f32()
    }

    fn trim_charts(&mut self, t: f32) {
        let keep = history_secs(self.interval);
        while self.history.front().is_some_and(|(at, _)| t - at > keep) {
            self.history.pop_front();
        }
        for (_, track) in &mut self.gpu_tracks {
            while track.len() > self.history.len() {
                track.pop_front();
            }
        }
        while self.long.front().is_some_and(|(at, _)| t - at > LONG_SECS) {
            self.long.pop_front();
        }
    }

    /// The system the host said it is, once it has said.
    pub fn system(&self) -> Option<&System> {
        (!self.system.kind.is_empty()).then_some(&self.system)
    }

    /// What the host said it is, when the script does not know it.
    pub fn unsupported(&self) -> Option<&str> {
        self.unsupported.as_deref()
    }

    #[cfg(test)]
    fn now(&self) -> Option<&Now> {
        self.now.as_ref()
    }

    /// A run of the script started again: what it says of the system comes
    /// again, and a sample it was in the middle of is gone.
    pub fn restarted(&mut self) {
        self.in_sample = false;
        self.section = Section::None;
        self.raw = Raw::default();
    }

    /// One line of the script's; true when it ended a sample.
    pub fn line(&mut self, line: &str) -> bool {
        self.line_at(line, Instant::now())
    }

    fn line_at(&mut self, line: &str, at: Instant) -> bool {
        let line = line.trim_end();
        if let Some(rest) = line.strip_prefix('@') {
            let (tag, value) = rest.split_once(' ').unwrap_or((rest, ""));
            let value = value.trim();
            match tag {
                "t" => {
                    self.in_sample = true;
                    self.section = Section::None;
                    self.raw = Raw::default();
                    return false;
                }
                "e" if self.in_sample => {
                    self.in_sample = false;
                    self.section = Section::None;
                    let raw = std::mem::take(&mut self.raw);
                    self.sample(raw, at);
                    return true;
                }
                "f" if self.in_sample => self.section = Section::File(value.to_string()),
                "gpu" if self.in_sample => self.section = Section::Gpu,
                "df" if self.in_sample => {
                    self.section = Section::Df;
                    self.raw.mounts = Some(Vec::new());
                }
                "vm" if self.in_sample => self.section = Section::Vm,
                "net" if self.in_sample => self.section = Section::Net,
                "io" if self.in_sample => self.section = Section::Io,
                "now" if self.in_sample => self.raw.now = value.parse().ok(),
                "load" if self.in_sample => self.raw.load = mac_load(value),
                "swap" if self.in_sample => self.raw.swap = mac_swap(value),
                // A run of the script begins: what it says of the system
                // replaces what the run before said.
                "linux" | "macos" | "windows" => {
                    self.system.kind = tag.into();
                    self.sensors.clear();
                    self.ips.clear();
                    self.nics.clear();
                }
                "osid" => self.system.os_id = value.to_lowercase(),
                "ip" => {
                    let mut f = value.split_whitespace();
                    if let (Some(name), Some(addr)) = (f.next(), f.next()) {
                        // macOS gives the mask apart, in hex.
                        let addr = match (addr.contains('/'), f.next().and_then(prefix_of_mask)) {
                            (false, Some(prefix)) => format!("{addr}/{prefix}"),
                            _ => addr.to_string(),
                        };
                        if self.ips.len() < LISTED && !self.ips.iter().any(|(n, _)| n == name) {
                            self.ips.push((name.to_string(), addr));
                        }
                    }
                }
                // Windows' interfaces have spaces in their names, so each
                // name is the rest of its line.
                "nic" if self.nics.len() < LISTED => self.nics.push(value.to_string()),
                "addr" => {
                    if let Some((addr, name)) = value.split_once(' ') {
                        if self.ips.len() < LISTED && !self.ips.iter().any(|(n, _)| n == name) {
                            self.ips.push((name.to_string(), addr.to_string()));
                        }
                    }
                }
                "gpudriver" => self.system.gpu_driver = Some(value.to_string()).filter(|v| !v.is_empty()),
                "cuda" => self.system.cuda = Some(value.to_string()).filter(|v| !v.is_empty()),
                "gpuapps" if self.in_sample => {
                    self.section = Section::GpuApps;
                    self.raw.gpu_apps = Some(Vec::new());
                }
                "unsupported" => self.unsupported = Some(value.to_string()),
                "host" => self.system.host = value.to_string(),
                "kernel" => self.system.kernel = value.to_string(),
                "arch" => self.system.arch = value.to_string(),
                "os" => self.system.os = value.trim_matches('"').trim().to_string(),
                "cpu" => self.system.cpu_model = squash(value),
                "ncpu" => self.system.cores = value.parse::<u32>().ok().filter(|n| *n as usize <= CORES).unwrap_or(0),
                "memsize" => self.memsize = value.parse().ok(),
                "boot" => self.boot = value.parse().ok(),
                "container" => self.system.container = Some(value.to_string()).filter(|c| !c.is_empty()),
                "cpumax" => self.system.cpu_limit = cpu_limit(value),
                "nics" => self.nics = value.split_whitespace().map(str::to_string).collect(),
                "disks" => self.disks = value.split_whitespace().map(str::to_string).collect(),
                "sensor" if self.sensors.len() < LISTED => {
                    let (file, name) = value.split_once(' ').unwrap_or((value, ""));
                    self.sensors.push((file.to_string(), name.trim().to_string()));
                }
                _ => {}
            }
            return false;
        }
        if self.in_sample {
            self.sample_line(line);
        }
        false
    }

    fn sample_line(&mut self, line: &str) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.is_empty() {
            return;
        }
        let raw = &mut self.raw;
        match &self.section {
            Section::File(file) => match file.as_str() {
                "/proc/uptime" => raw.uptime = fields[0].parse().ok(),
                "/proc/loadavg" => {
                    let n: Vec<f32> = fields.iter().take(3).filter_map(|f| f.parse().ok()).collect();
                    if n.len() == 3 {
                        raw.load = Some([n[0], n[1], n[2]]);
                    }
                }
                // The total, then each processor's, up to the most taken in.
                "/proc/stat" if raw.cpus.len() > CORES => {}
                "/proc/stat" => {
                    if let Some(times) = CpuTimes::parse(&fields[1..]) {
                        raw.cpus.push((fields[0].to_string(), times));
                    }
                }
                "/proc/meminfo" => {
                    if let (Some(key), Some(Ok(kb))) = (fields[0].strip_suffix(':'), fields.get(1).map(|v| v.parse())) {
                        raw.meminfo.insert(key.to_string(), kb);
                    }
                }
                "/proc/net/dev" => {
                    // "eth0: 123 ..." or "eth0:123 ..." (no space on old
                    // kernels when the count is long).
                    if let Some((name, rest)) = line.trim_start().split_once(':') {
                        let n: Vec<u64> = rest.split_whitespace().filter_map(|f| f.parse().ok()).collect();
                        if n.len() >= 9 {
                            raw.net.push((name.trim().to_string(), n[0], n[8]));
                        }
                    }
                }
                "/proc/diskstats" => {
                    if fields.len() >= 10 {
                        if let (Ok(read), Ok(written)) = (fields[5].parse(), fields[9].parse()) {
                            raw.disks.push((fields[2].to_string(), read, written));
                        }
                    }
                }
                file if file.ends_with("memory.stat") => {
                    if let Some(Ok(bytes)) = fields.get(1).map(|v| v.parse()) {
                        raw.cgroup_inactive = Some(bytes);
                    }
                }
                file if file.starts_with("/sys/fs/cgroup") => {
                    raw.cgroup.insert(file.rsplit('/').next().unwrap_or(file).to_string(), fields[0].to_string());
                }
                file => {
                    if let (Some((_, name)), Ok(milli)) =
                        (self.sensors.iter().find(|(f, _)| f == file), fields[0].parse::<f32>())
                    {
                        raw.temps.push((name.clone(), milli / 1000.0));
                    }
                }
            },
            Section::Gpu => {
                let cols: Vec<&str> = line.split(',').map(str::trim).collect();
                if cols.len() >= 5 {
                    // "[N/A]" where the card has no such thing (no fan).
                    let num = |at: usize| cols.get(at).and_then(|s| s.parse::<f32>().ok());
                    raw.gpus.push(Gpu {
                        name: cols[0].to_string(),
                        util: num(1),
                        mem_used: num(2).map(|mib| (mib as u64) << 20),
                        mem_total: num(3).map(|mib| (mib as u64) << 20),
                        temp: num(4),
                        fan: num(5),
                        power: num(6),
                        power_limit: num(7),
                        processes: Vec::new(),
                        uuid: cols.get(8).unwrap_or(&"").to_string(),
                    });
                }
            }
            Section::GpuApps => {
                // uuid, pid, MiB, then the program's path, commas and all.
                let cols: Vec<&str> = line.splitn(4, ',').map(str::trim).collect();
                let [uuid, pid, mib, path] = cols.as_slice() else { return };
                let Ok(pid) = pid.parse() else { return };
                let name = path.rsplit('/').next().unwrap_or(path);
                let mem = mib
                    .parse::<u64>()
                    .ok()
                    .map(|mib| mib.saturating_mul(1 << 20));
                if let Some(apps) = raw.gpu_apps.as_mut() {
                    apps.push((uuid.to_string(), GpuProcess { pid, name: name.to_string(), mem }));
                }
            }
            Section::Df => {
                if fields.len() >= 6 {
                    if let (Ok(total), Ok(used), Ok(avail)) =
                        (fields[1].parse::<u64>(), fields[2].parse::<u64>(), fields[3].parse::<u64>())
                    {
                        // The mount point is the rest, spaces and all.
                        let path = nth_rest(line, 5).to_string();
                        if let Some(mounts) = raw.mounts.as_mut() {
                            // What may be used is what is and what is
                            // left (blocks kept for root are neither):
                            // the share `df` shows. APFS volumes share
                            // one space, so theirs is the container's.
                            let size = (used + avail).min(total.max(used + avail));
                            mounts.push((fields[0].to_string(), Mount { path, used: used * 1024, total: size * 1024 }));
                        }
                    }
                }
            }
            Section::Vm => {
                if let Some(size) = line.split("page size of ").nth(1) {
                    raw.page = size.split_whitespace().next().and_then(|n| n.parse().ok()).unwrap_or(4096);
                } else if let Some((key, value)) = line.split_once(':') {
                    if let Ok(pages) = value.trim().trim_end_matches('.').parse::<u64>() {
                        raw.vm.insert(key.trim().to_string(), pages);
                    }
                }
            }
            Section::Net => {
                // Name Mtu Network Address Ipkts Ierrs Ibytes Opkts Oerrs
                // Obytes Coll; an interface without an address has one
                // field fewer, so the counts are taken from the end.
                let n = fields.len();
                if n >= 8 {
                    if let (Ok(rx), Ok(tx)) = (fields[n - 5].parse(), fields[n - 2].parse()) {
                        raw.net.push((fields[0].to_string(), rx, tx));
                    }
                }
            }
            Section::Io => {
                // Per disk "KB/t tps MB/s", then "us sy id", then the load.
                let n: Vec<f32> = fields.iter().filter_map(|f| f.parse().ok()).collect();
                if n.len() >= 6 && n.len() == fields.len() {
                    let cpu_at = n.len() - 6;
                    let (us, sy, id) = (n[cpu_at], n[cpu_at + 1], n[cpu_at + 2]);
                    let mbs: f64 = (0..cpu_at / 3).map(|d| n[d * 3 + 2] as f64).sum();
                    let cpu = Cpu {
                        total: (100.0 - id).clamp(0.0, 100.0),
                        user: us,
                        system: sy,
                        ..Default::default()
                    };
                    raw.io = Some((cpu, mbs * 1_048_576.0));
                }
            }
            Section::None => {}
        }
    }
}

impl Stats {
    /// Sets a sample against the one before: rates, shares, the charts.
    fn sample(&mut self, raw: Raw, at: Instant) {
        let mac = self.system.kind == "macos";
        let windows = self.system.kind == "windows";
        // The host's own clock where it gives one; a host started again
        // since starts the counts over.
        let before = self.before.take().filter(|(b, _)| match (b.uptime, raw.uptime) {
            (Some(was), Some(is)) => is > was,
            _ => true,
        });
        let interval = self.interval as f64;
        let dt = before.as_ref().map(|(b, then)| match (b.uptime, raw.uptime, b.now, raw.now) {
            // Linux: the host's own clock, to the hundredth.
            (Some(was), Some(is), ..) => is - was,
            // macOS: other tools run in addition to iostat's wait. Count
            // their time too, independently of when SSH delivers a batch.
            (.., Some(was), Some(is)) if is > was => is - was,
            (.., Some(_), Some(_)) => interval,
            _ => at.saturating_duration_since(*then).as_secs_f64(),
        });
        let dt = dt.filter(|dt| *dt > 0.05);
        let mut now = Now {
            rates_pending: dt.is_none(),
            uptime: raw.uptime.or_else(|| Some(raw.now? - self.boot?)).filter(|up| *up >= 0.0),
            load: raw.load,
            ..Default::default()
        };

        // Processors.
        if mac {
            now.cpu = raw.io.as_ref().map(|(cpu, _)| cpu.clone());
        } else {
            let cores = raw.cpus.iter().filter(|(name, _)| name != "cpu").count() as u32;
            if cores > 0 {
                self.system.cores = cores;
            }
            if let Some((b, _)) = &before {
                let was: HashMap<&str, &CpuTimes> = b.cpus.iter().map(|(n, t)| (n.as_str(), t)).collect();
                // Each kind of time's share of the time gone by: user,
                // system, nice, I/O wait, steal. Waiting on I/O is time the
                // processor could not idle, and counts as busy, as its
                // segment on the page shows it.
                let share = |name: &str, is: &CpuTimes| -> Option<[f32; 5]> {
                    let was = was.get(name)?;
                    let total = is.total.checked_sub(was.total).filter(|t| *t > 0)? as f32;
                    let d = |a: u64, b: u64| round1((a.saturating_sub(b) as f32 * 100.0 / total).clamp(0.0, 100.0));
                    Some([
                        d(is.user, was.user),
                        d(is.system, was.system),
                        d(is.nice, was.nice),
                        d(is.iowait, was.iowait),
                        d(is.steal, was.steal),
                    ])
                };
                if let Some(all) = raw.cpus.iter().find(|(n, _)| n == "cpu").and_then(|(n, t)| share(n, t)) {
                    now.cpu = Some(Cpu {
                        total: round1(all.iter().sum::<f32>().min(100.0)),
                        user: all[0],
                        system: all[1],
                        // Windows counts none of these.
                        nice: (!windows).then_some(all[2]),
                        iowait: (!windows).then_some(all[3]),
                        steal: (!windows).then_some(all[4]),
                        cores: raw
                            .cpus
                            .iter()
                            .filter(|(n, _)| n != "cpu")
                            .map(|(n, t)| share(n, t).unwrap_or_default())
                            .collect(),
                    });
                } else {
                    // Counts that began anew tell nothing until the next
                    // sample: what was known last stays, and with it the
                    // page's card.
                    now.cpu = self.now.as_ref().and_then(|was| was.cpu.clone());
                }
            }
        }

        // Memory.
        now.memory = if mac { self.mac_memory(&raw) } else { linux_memory(&raw) };

        // Network.
        if let (Some((b, _)), Some(dt)) = (&before, dt) {
            let was: HashMap<&str, (u64, u64)> = b.net.iter().map(|(n, rx, tx)| (n.as_str(), (*rx, *tx))).collect();
            let physical = |name: &str| {
                if mac {
                    name.starts_with("en")
                } else if !windows && self.nics.is_empty() {
                    !virtual_interface(name)
                } else {
                    self.nics.iter().any(|n| n == name)
                }
            };
            let mut network = Network::default();
            let mut listed = Vec::new();
            for (name, rx, tx) in &raw.net {
                // Windows supplies the hardware flag and excludes loopback
                // at source. A tunnel can have any name, including "tap".
                if (!windows && (loopback(name) || virtual_interface(name) && !physical(name)))
                    || (*rx == 0 && *tx == 0)
                {
                    continue;
                }
                let Some((rx0, tx0)) = was.get(name.as_str()) else { continue };
                let rate = |is: u64, was: u64| (is.saturating_sub(was) as f64 / dt).round();
                let (rx, tx) = (rate(*rx, *rx0), rate(*tx, *tx0));
                if physical(name) {
                    network.rx += rx;
                    network.tx += tx;
                }
                let ip = self.ips.iter().find(|(n, _)| n == name).map(|(_, ip)| ip.clone());
                listed.push((physical(name), Interface { name: name.clone(), rx, tx, ip }));
            }
            // A machine whose own interfaces cannot be told (a container's
            // are virtual): all it has but the loopback.
            if !windows && !listed.iter().any(|(own, _)| *own) {
                network.rx = listed.iter().map(|(_, i)| i.rx).sum();
                network.tx = listed.iter().map(|(_, i)| i.tx).sum();
            }
            listed.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
            network.interfaces = listed.into_iter().map(|(_, i)| i).collect();
            now.network = Some(network);
        }

        // Disks.
        if let Some(mounts) = raw.mounts.clone() {
            self.mounts = match self.system.kind.as_str() {
                "macos" => mac_mounts(mounts),
                "windows" => windows_mounts(mounts),
                _ => linux_mounts(mounts),
            };
        }
        let rates = if mac {
            raw.io.as_ref().map(|(_, bytes)| (bytes.round(), 0.0))
        } else {
            match (&before, dt) {
                (Some((b, _)), Some(dt)) => {
                    let previous: HashMap<_, _> = b.disks.iter().map(|(name, r, w)| (name, (*r, *w))).collect();
                    let (mut read, mut written) = (0.0, 0.0);
                    for (name, r, w) in &raw.disks {
                        if let Some(&(r0, w0)) = previous.get(name) {
                            read += r.saturating_sub(r0) as f64;
                            written += w.saturating_sub(w0) as f64;
                        }
                    }
                    Some(((read * 512.0 / dt).round(), (written * 512.0 / dt).round()))
                }
                _ => None,
            }
        };
        if rates.is_some() || !self.mounts.is_empty() {
            let (read, write) = rates.unwrap_or_default();
            now.disk = Some(Disk { read, write, combined: mac, mounts: self.mounts.clone() });
        }

        // The programs on each GPU, read every few samples.
        if let Some(apps) = raw.gpu_apps.clone() {
            self.gpu_apps = apps;
        }
        now.gpus = raw.gpus.clone();
        for gpu in &mut now.gpus {
            gpu.processes =
                self.gpu_apps.iter().filter(|(uuid, _)| *uuid == gpu.uuid).map(|(_, app)| app.clone()).collect();
        }
        now.temps = temps(&raw.temps);

        // When on the charts: after the sample before by the time between
        // them as the host measured it, so samples that reach the phone in
        // a bunch are still apart.
        let t = match (self.clock, dt) {
            (Some(last), Some(dt)) => last + dt as f32,
            (Some(last), None) => self.elapsed(at).max(last + self.interval as f32),
            (None, _) => self.elapsed(at),
        };
        self.clock = Some(t);
        // The rates, once there are rates.
        if dt.is_some() {
            let net = now.network.as_ref();
            let disk = now.disk.as_ref();
            self.history.push_back((
                t,
                [
                    net.map_or(0.0, |n| n.rx as f32),
                    net.map_or(0.0, |n| n.tx as f32),
                    disk.map_or(0.0, |d| d.read as f32),
                    disk.map_or(0.0, |d| d.write as f32),
                ],
            ));
            self.counted += 1;
            // Each GPU's use and memory with them, by its id: a card that
            // went (one fallen off the bus) takes its chart with it, and
            // the ones after it keep theirs.
            let ids: Vec<String> = now.gpus.iter().enumerate().map(|(i, gpu)| gpu_id(gpu, i)).collect();
            self.gpu_tracks.retain(|(id, _)| ids.contains(id));
            for (id, gpu) in ids.into_iter().zip(&now.gpus) {
                let shares = [gpu.util.map(round1), gpu_memory_share(gpu)];
                match self.gpu_tracks.iter_mut().find(|(at, _)| *at == id) {
                    Some((_, track)) => track.push_back(shares),
                    None => self.gpu_tracks.push((id, VecDeque::from([shares]))),
                }
            }
        }
        // The load, a point every ten seconds for an hour.
        if let Some(load) = now.load {
            if self.long.back().is_none_or(|(last, _)| t - last >= LONG_STEP - 0.5) {
                self.long.push_back((t, load));
            }
        }
        self.trim_charts(t);
        let mut kept = raw;
        kept.mounts = None;
        self.before = Some((kept, at));
        self.now = Some(now);
    }

    fn mac_memory(&self, raw: &Raw) -> Option<Memory> {
        let total = self.memsize?;
        let page = if raw.page > 0 { raw.page } else { 4096 };
        let vm = |key: &str| raw.vm.get(key).copied();
        let pages = |key: &str| vm(key).unwrap_or(0);
        let wired = pages("Pages wired down");
        let compressed = pages("Pages occupied by compressor");
        let purgeable = pages("Pages purgeable");
        // Activity Monitor's "Memory Used": the apps' own, wired and
        // compressed.
        let used = match vm("Anonymous pages") {
            Some(anonymous) => anonymous.saturating_sub(purgeable) + wired + compressed,
            None => pages("Pages active") + wired + compressed,
        } * page;
        let cache = match vm("File-backed pages") {
            Some(file) => file + purgeable,
            None => pages("Pages inactive") + purgeable,
        } * page;
        let used = used.min(total);
        let (swap_total, swap_used) = raw.swap.unwrap_or_default();
        Some(Memory {
            total,
            used,
            cache: cache.min(total - used),
            free: pages("Pages free") * page,
            swap_total,
            swap_used,
            limited: false,
        })
    }

    /// The page's view, as published.
    pub fn snapshot(&self, state: &'static str, reason: Option<String>, latency_ms: Option<u32>, revision: u64) -> Snapshot {
        let mut history = History { first: self.counted - self.history.len() as u64, ..History::default() };
        for (t, v) in &self.history {
            history.t.push(round1(*t));
            history.rx.push(v[0].round());
            history.tx.push(v[1].round());
            history.read.push(v[2].round());
            history.write.push(v[3].round());
        }
        if let Some(now) = &self.now {
            for (i, gpu) in now.gpus.iter().enumerate() {
                let id = gpu_id(gpu, i);
                let track = self.gpu_tracks.iter().find(|(at, _)| *at == id).map(|(_, track)| track);
                let len = track.map_or(0, VecDeque::len);
                let kept = len.min(self.history.len());
                // A card seen only lately: nothing before it came.
                let missing = self.history.len() - kept;
                let mut chart = GpuHistory { util: vec![None; missing], mem: vec![None; missing] };
                for [util, mem] in track.into_iter().flatten().skip(len - kept) {
                    chart.util.push(*util);
                    chart.mem.push(*mem);
                }
                history.gpus.push(chart);
            }
        }
        let mut load_history = LoadHistory::default();
        for (t, v) in &self.long {
            load_history.t.push(round1(*t));
            load_history.one.push(v[0]);
            load_history.five.push(v[1]);
            load_history.fifteen.push(v[2]);
        }
        Snapshot {
            revision,
            state,
            reason,
            interval: self.interval,
            latency_ms,
            system: self.system().cloned(),
            now: self.now.clone(),
            history,
            load_history,
            started_ms: self.started_ms,
        }
    }
}

/// macOS's netmask, "0xffffff00", as a prefix length.
fn prefix_of_mask(mask: &str) -> Option<u32> {
    let bits = u32::from_str_radix(mask.strip_prefix("0x")?, 16).ok()?;
    (bits.leading_ones() + bits.trailing_zeros() == 32).then(|| bits.count_ones())
}

fn round1(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

/// A GPU as its charts know it: by its id, or where nvidia-smi gave none,
/// by its place in the list.
fn gpu_id(gpu: &Gpu, index: usize) -> String {
    if gpu.uuid.is_empty() {
        format!("#{index}")
    } else {
        gpu.uuid.clone()
    }
}

/// How full a GPU's memory is, in percent.
fn gpu_memory_share(gpu: &Gpu) -> Option<f32> {
    let (used, total) = (gpu.mem_used?, gpu.mem_total.filter(|t| *t > 0)?);
    Some(round1((used as f64 * 100.0 / total as f64).min(100.0) as f32))
}

/// Runs of spaces as one, as some processors name themselves.
fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What is left of `line` after its first `n` fields.
fn nth_rest(line: &str, n: usize) -> &str {
    let mut rest = line.trim_start();
    for _ in 0..n {
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        rest = rest[end..].trim_start();
    }
    rest
}

fn loopback(name: &str) -> bool {
    name == "lo" || name.starts_with("lo0") || name == "lo0"
}

/// Interfaces a machine makes for its containers, bridges and tunnels of
/// its own: their traffic passes its own interfaces too, or never leaves.
fn virtual_interface(name: &str) -> bool {
    const PREFIXES: [&str; 18] = [
        "veth", "docker", "br-", "virbr", "vnet", "cni", "flannel", "cali", "lxc", "lxd", "tap", "kube", "awdl", "llw",
        "utun", "bridge", "anpi", "gif",
    ];
    PREFIXES.iter().any(|p| name.starts_with(p)) || name.starts_with("ap") && mac_like(name) || name.starts_with("stf")
}

fn mac_like(name: &str) -> bool {
    name.len() <= 4 && name.chars().skip(2).all(|c| c.is_ascii_digit())
}

/// `/proc/meminfo` (and a container's limit, when it has one below it).
fn linux_memory(raw: &Raw) -> Option<Memory> {
    let kb = |key: &str| raw.meminfo.get(key).map(|v| v * 1024);
    let total = kb("MemTotal")?;
    let free = kb("MemFree").unwrap_or(0);
    let buffers = kb("Buffers").unwrap_or(0);
    let cached = kb("Cached").unwrap_or(0);
    let available = kb("MemAvailable").unwrap_or(free + buffers + cached);
    let swap_total = kb("SwapTotal").unwrap_or(0);
    let mut memory = Memory {
        total,
        used: total.saturating_sub(available),
        cache: (buffers + cached + kb("SReclaimable").unwrap_or(0)).saturating_sub(kb("Shmem").unwrap_or(0)),
        free,
        swap_total,
        swap_used: swap_total.saturating_sub(kb("SwapFree").unwrap_or(0)),
        limited: false,
    };
    let number = |keys: [&str; 2]| keys.iter().find_map(|k| raw.cgroup.get(*k)).and_then(|v| v.parse::<u64>().ok());
    if let (Some(limit), Some(usage)) =
        (number(["memory.max", "memory.limit_in_bytes"]), number(["memory.current", "memory.usage_in_bytes"]))
    {
        if limit > 0 && limit < total {
            let inactive = raw.cgroup_inactive.unwrap_or(0).min(usage);
            memory.total = limit;
            memory.used = (usage - inactive).min(limit);
            memory.cache = inactive.min(limit - memory.used);
            memory.free = limit.saturating_sub(usage);
            memory.limited = true;
        }
    }
    memory.cache = memory.cache.min(memory.total.saturating_sub(memory.used));
    Some(memory)
}

/// File systems on devices, each once: one mounted at several places (a
/// bind mount, a btrfs subvolume, a FUSE layer over a folder of another)
/// under the shortest of them.
fn linux_mounts(mounts: Vec<(String, Mount)>) -> Vec<Mount> {
    let mut by_device: Vec<(String, Mount)> = Vec::new();
    for (device, mount) in mounts {
        if mount.total == 0 || mount.path.starts_with("/snap/") || mount.path.starts_with("/var/lib/docker/") {
            continue;
        }
        // A FUSE layer or bind of a folder shows the numbers of the file
        // system under it; two disks of their own are never one.
        let layered = !device.starts_with("/dev/");
        let same =
            |(d, m): &&mut (String, Mount)| *d == device || layered && m.total == mount.total && m.used == mount.used;
        match by_device.iter_mut().find(same) {
            Some((_, kept)) if mount.path.len() < kept.path.len() => *kept = mount,
            Some(_) => {}
            None => by_device.push((device, mount)),
        }
    }
    let mut kept: Vec<Mount> = by_device.into_iter().map(|(_, m)| m).collect();
    kept.sort_by(|a, b| (a.path != "/").cmp(&(b.path != "/")).then_with(|| a.path.cmp(&b.path)));
    kept
}

/// Windows' drives, and the volumes it has in folders of others, by name.
fn windows_mounts(mounts: Vec<(String, Mount)>) -> Vec<Mount> {
    let mut kept: Vec<Mount> = mounts
        .into_iter()
        .map(|(_, m)| m)
        .filter(|m| m.total > 0)
        .collect();
    kept.sort_by(|a, b| a.path.cmp(&b.path));
    kept
}

/// macOS's volumes as Finder has them: the startup disk's data volume as
/// "/", and disks attached under /Volumes; the system's own volumes left
/// out.
fn mac_mounts(mounts: Vec<(String, Mount)>) -> Vec<Mount> {
    let data = mounts.iter().any(|(_, m)| m.path == "/System/Volumes/Data");
    let mut kept: Vec<Mount> = mounts
        .into_iter()
        .filter_map(|(_, mut m)| {
            if m.path == "/System/Volumes/Data" {
                m.path = "/".into();
                Some(m)
            } else if m.path == "/" {
                (!data).then_some(m)
            } else if m.path.starts_with("/Volumes/") {
                Some(m)
            } else {
                None
            }
        })
        .filter(|m| m.total > 0)
        .collect();
    kept.sort_by(|a, b| (a.path != "/").cmp(&(b.path != "/")).then_with(|| a.path.cmp(&b.path)));
    kept
}

/// Sensors under names a person knows, the processor's first, the same
/// name numbered.
fn temps(read: &[(String, f32)]) -> Vec<Temp> {
    let label = |chip: &str| -> String {
        match chip {
            "coretemp" | "k10temp" | "zenpower" | "cpu_thermal" | "cpu-thermal" | "soc_thermal" | "x86_pkg_temp"
            | "cpu" => "CPU".into(),
            "nvme" => "NVMe".into(),
            "acpitz" => "ACPI".into(),
            "amdgpu" => "GPU".into(),
            chip if chip.starts_with("iwlwifi") => "Wi-Fi".into(),
            "" => "Sensor".into(),
            chip => chip.to_string(),
        }
    };
    let mut out: Vec<Temp> = Vec::new();
    for (chip, celsius) in read {
        // A sensor that is not there reads nonsense.
        if !(-40.0..=150.0).contains(celsius) || *celsius == 0.0 {
            continue;
        }
        let base = label(chip);
        let same = out.iter().filter(|t| t.name == base || t.name.starts_with(&format!("{base} "))).count();
        let name = if same == 0 { base } else { format!("{base} {}", same + 1) };
        out.push(Temp { name, celsius: round1(*celsius) });
    }
    out.sort_by_key(|t| !t.name.starts_with("CPU"));
    out
}

/// `{ 1.90 2.01 2.03 }`
fn mac_load(value: &str) -> Option<[f32; 3]> {
    let n: Vec<f32> = value.trim_matches(|c| c == '{' || c == '}').split_whitespace().filter_map(|f| f.parse().ok()).collect();
    (n.len() >= 3).then(|| [n[0], n[1], n[2]])
}

/// `total = 2048.00M  used = 1081.50M  free = 966.50M  (encrypted)`
fn mac_swap(value: &str) -> Option<(u64, u64)> {
    let size = |key: &str| -> Option<u64> {
        let at = value.find(&format!("{key} = "))? + key.len() + 3;
        let word = value[at..].split_whitespace().next()?;
        let (number, unit) = word.split_at(word.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(word.len()));
        let n: f64 = number.parse().ok()?;
        let scale = match unit {
            "K" => 1u64 << 10,
            "M" => 1 << 20,
            "G" => 1 << 30,
            "T" => 1 << 40,
            _ => 1,
        };
        Some((n * scale as f64) as u64)
    };
    Some((size("total")?, size("used")?))
}

/// cgroup v2's `cpu.max` ("max 100000", "200000 100000") or v1's quota
/// and period ("-1 100000"): the processors a container may use.
fn cpu_limit(value: &str) -> Option<f32> {
    let mut fields = value.split_whitespace();
    let quota: f64 = fields.next()?.parse().ok().filter(|q: &f64| *q > 0.0)?;
    let period: f64 = fields.next()?.parse().ok().filter(|p: &f64| *p > 0.0)?;
    Some((quota / period) as f32)
}

// ---------------------------------------------------------------------
// Reading the process list.

/// Turns what the process script prints into the list the page shows.
#[derive(Default)]
pub struct ProcessReader {
    unsupported: Option<String>,
    rows: Vec<Process>,
    matched: u32,
    total: u32,
    reading: Option<(u32, u32, Vec<Process>)>,
}

impl ProcessReader {
    /// One line of the script's; true when it ended a list.
    pub fn line(&mut self, line: &str) -> bool {
        let line = line.trim_end();
        if let Some(rest) = line.strip_prefix("@p ") {
            let mut n = rest.split_whitespace().map(|f| f.parse::<u32>().unwrap_or(0));
            self.reading = Some((n.next().unwrap_or(0), n.next().unwrap_or(0), Vec::new()));
            return false;
        }
        if let Some(rest) = line.strip_prefix("@unsupported") {
            self.unsupported = Some(rest.trim().to_string());
            return false;
        }
        if line == "@e" {
            if let Some((matched, total, mut rows)) = self.reading.take() {
                rows.sort_by(|a, b| {
                    b.cpu.unwrap_or(-1.0).total_cmp(&a.cpu.unwrap_or(-1.0)).then_with(|| b.mem.cmp(&a.mem))
                });
                self.rows = rows;
                self.matched = matched;
                self.total = total;
                return true;
            }
            return false;
        }
        if let Some((_, _, rows)) = self.reading.as_mut() {
            let mut fields = line.trim_start().splitn(5, ' ');
            let (Some(pid), Some(cpu), Some(kb), Some(user), Some(name)) =
                (fields.next(), fields.next(), fields.next(), fields.next(), fields.next())
            else {
                return false;
            };
            let (Ok(pid), Ok(cpu), Ok(kb)) = (pid.parse::<u32>(), cpu.parse::<f32>(), kb.parse::<u64>()) else {
                return false;
            };
            if rows.len() == MAX_PROCESS_ROWS {
                self.reading = None;
                return false;
            }
            rows.push(Process {
                pid,
                name: name.chars().filter(|c| !c.is_control()).collect(),
                user: user.chars().filter(|c| !c.is_control()).collect(),
                cpu: (cpu >= 0.0).then(|| round1(cpu)),
                mem: kb.saturating_mul(1024),
            });
        }
        false
    }

    pub fn unsupported(&self) -> Option<&str> {
        self.unsupported.as_deref()
    }
}

// ---------------------------------------------------------------------
// The core thread's side: the channels open for the page, and what it is
// told of them.

struct StatsRun {
    generation: u64,
    stats: Stats,
    state: &'static str,
    reason: Option<String>,
    latency_ms: Option<u32>,
}

struct ProcessRun {
    generation: u64,
    /// Its channel was asked for: not before the page's stats.
    opened: bool,
    interval: u32,
    query: String,
    reader: ProcessReader,
    state: &'static str,
    reason: Option<String>,
}

/// What a page asked to see of the host, and how its channels stand. The
/// network thread starts a run that ends by itself again; one that fails
/// is said to the page, which may ask again.
#[derive(Default)]
pub struct Monitor {
    generations: u64,
    revision: u64,
    stats: Option<StatsRun>,
    processes: Option<ProcessRun>,
    /// While away from the page: when to close the stats channel, then
    /// when even the longest chart will have nothing left to show.
    deadline: Option<Instant>,
    charts: Option<Stats>,
}

impl Monitor {
    fn next_generation(&mut self) -> u64 {
        self.generations += 1;
        self.generations
    }

    /// The page is on show: the host's stats every `interval` seconds. A
    /// page shown again, or another interval, keeps the charts.
    pub fn start(&mut self, interval: u32, link: Option<&SshLink>, notify: &dyn Notify) {
        let interval = interval_of(interval);
        self.deadline = None;
        let stats = match self.stats.take() {
            Some(run) if run.stats.interval == interval && run.state != "failed" && run.state != "unsupported" => {
                self.stats = Some(run);
                self.publish(notify);
                return;
            }
            Some(mut run) => {
                close(link, run.generation);
                run.stats.interval = interval;
                run.stats.restarted();
                run.stats
            }
            None => {
                self.charts.take().and_then(|mut stats| {
                    stats.interval = interval;
                    stats.trim_charts(stats.elapsed(Instant::now()));
                    (!stats.history.is_empty() || !stats.long.is_empty()).then_some(stats)
                }).unwrap_or_else(|| Stats::new(interval))
            }
        };
        let generation = self.next_generation();
        self.stats = Some(StatsRun { generation, stats, state: "waiting", reason: None, latency_ms: None });
        self.open_stats(link);
        // A process list asked for before the stats, or at another pace.
        if let Some(query) =
            self.processes.as_ref().filter(|p| !p.opened || p.interval != interval).map(|p| p.query.clone())
        {
            if let Some(run) = self.processes.as_mut() {
                if run.opened {
                    close(link, run.generation);
                }
                run.opened = false;
            }
            self.processes(true, &query, link, notify);
        }
        self.publish(notify);
    }

    pub fn visible(&self) -> bool {
        self.stats.is_some() && self.deadline.is_none()
    }

    pub fn deadline(&self) -> Option<Instant> {
        let due = self.deadline?;
        let Some(charts) = &self.charts else { return Some(due) };
        let now = Instant::now();
        let left = LONG_SECS + charts.clock.unwrap_or_default() - charts.elapsed(now);
        Some(due.min(now + Duration::from_secs_f32(left.clamp(0.0, LONG_SECS))))
    }

    /// A short visit to another page keeps the charts advancing. The
    /// process list, including any search, is only read while visible.
    pub fn leave(&mut self, link: Option<&SshLink>) {
        self.stop_processes(link);
        if self.stats.is_some() && self.deadline.is_none() {
            self.deadline = Some(Instant::now() + KEEP_SAMPLING);
        }
    }

    pub fn expire(&mut self, link: Option<&SshLink>) {
        if self.stats.is_some() {
            self.stop(link);
        } else {
            self.charts = None;
            self.deadline = None;
        }
    }

    /// No more remote work. Keep only the charts and their clock, never
    /// the process list or the counters used to compute a rate.
    pub fn stop(&mut self, link: Option<&SshLink>) {
        if let Some(run) = self.stats.take() {
            close(link, run.generation);
            let s = run.stats;
            self.deadline = None;
            if !s.history.is_empty() || !s.long.is_empty() {
                self.charts = Some(Stats {
                    started: s.started,
                    started_ms: s.started_ms,
                    clock: s.clock,
                    history: s.history,
                    gpu_tracks: s.gpu_tracks,
                    counted: s.counted,
                    long: s.long,
                    ..Stats::new(s.interval)
                });
                self.deadline = Some(Instant::now() + Duration::from_secs_f32(LONG_SECS));
            }
        }
        self.stop_processes(link);
    }

    fn stop_processes(&mut self, link: Option<&SshLink>) {
        if let Some(run) = self.processes.take().filter(|run| run.opened) {
            close(link, run.generation);
        }
    }

    /// The process list is on show (`on`), searched for `query`, or no
    /// longer. Asked before the page's stats (the two come back to the
    /// screen in either order), it waits for them.
    pub fn processes(&mut self, on: bool, query: &str, link: Option<&SshLink>, notify: &dyn Notify) {
        if !on || self.deadline.is_some() {
            self.stop_processes(link);
            return;
        }
        let stats = self.stats.as_ref().map(|run| run.stats.interval);
        let interval = stats.unwrap_or(DEFAULT_INTERVAL);
        let query = clean_query(query);
        if let Some(run) = &self.processes {
            if run.query == query && run.interval == interval && run.state != "failed" && (run.opened || stats.is_none()) {
                self.publish_processes(notify);
                return;
            }
        }
        let kept = self.processes.take().map(|run| {
            if run.opened {
                close(link, run.generation);
            }
            run
        });
        let generation = self.next_generation();
        let mut run = ProcessRun {
            generation,
            opened: false,
            interval,
            query: query.clone(),
            reader: ProcessReader::default(),
            state: "waiting",
            reason: None,
        };
        // The same search at another pace keeps its list until the next.
        if let Some(kept) = kept.filter(|kept| kept.query == query) {
            run.reader = kept.reader;
            run.state = kept.state;
        }
        if stats.is_some()
            && link.is_some_and(|link| {
                link.monitor_open(
                    generation,
                    Watch::Processes {
                        interval,
                        query: query.clone(),
                    },
                )
            })
        {
            run.opened = true;
            if run.state == "waiting" || run.state == "failed" || run.state == "disconnected" {
                run.state = "starting";
            }
        }
        self.processes = Some(run);
        self.publish_processes(notify);
    }

    fn open_stats(&mut self, link: Option<&SshLink>) {
        let Some(run) = self.stats.as_mut() else { return };
        run.reason = None;
        run.state = match link.is_some_and(|link| {
            link.monitor_open(
                run.generation,
                Watch::Stats {
                    interval: run.stats.interval,
                },
            )
        }) {
            true => "starting",
            false => "waiting",
        };
    }

    /// Lines a channel printed.
    pub fn lines(&mut self, generation: u64, lines: Vec<String>, notify: &dyn Notify) {
        if let Some(run) = self.stats.as_mut().filter(|run| run.generation == generation) {
            let mut sampled = false;
            for line in &lines {
                sampled |= run.stats.line(line);
            }
            if let Some(os) = run.stats.unsupported() {
                run.state = "unsupported";
                run.reason = Some(os.to_string());
                self.publish(notify);
            } else if sampled {
                run.state = "live";
                self.publish(notify);
            }
        } else if let Some(run) = self.processes.as_mut().filter(|run| run.generation == generation) {
            let mut listed = false;
            for line in &lines {
                listed |= run.reader.line(line);
            }
            if let Some(os) = run.reader.unsupported() {
                run.state = "unsupported";
                run.reason = Some(os.to_string());
                self.publish_processes(notify);
            } else if listed {
                run.state = "live";
                self.publish_processes(notify);
            }
        }
    }

    /// A channel opened (again, when a run ended by itself): it took
    /// `latency_ms` for the host to answer.
    pub fn opened(&mut self, generation: u64, latency_ms: u32) {
        if let Some(run) = self.stats.as_mut().filter(|run| run.generation == generation) {
            run.latency_ms = Some(latency_ms);
            run.stats.restarted();
        }
    }

    /// A channel ended other than by itself, or never opened.
    pub fn ended(&mut self, generation: u64, reason: String, notify: &dyn Notify) {
        if let Some(run) = self.stats.as_mut().filter(|run| run.generation == generation) {
            if run.state != "unsupported" {
                run.state = "failed";
                run.reason = Some(reason);
            }
            self.publish(notify);
        } else if let Some(run) = self.processes.as_mut().filter(|run| run.generation == generation) {
            if run.state != "unsupported" {
                run.state = "failed";
                run.reason = Some(reason);
            }
            self.publish_processes(notify);
        }
    }

    /// The connection is up (again): what the page wants opens on it.
    pub fn connected(&mut self, link: &SshLink, notify: &dyn Notify) {
        // The page may have gone away while the connection was down.
        // Only an existing channel may keep sampling during the grace period.
        if self.deadline.is_some() {
            self.stop(None);
            return;
        }
        if self.stats.as_ref().is_some_and(|run| run.state != "unsupported") {
            let generation = self.next_generation();
            if let Some(run) = self.stats.as_mut() {
                run.generation = generation;
                run.stats.restarted();
            }
            self.open_stats(Some(link));
            self.publish(notify);
        }
        if let Some(query) = self.processes.as_ref().filter(|run| run.state != "unsupported").map(|run| run.query.clone()) {
            // As a new search: the run before went with the connection.
            if let Some(run) = self.processes.as_mut() {
                run.state = "failed";
            }
            self.processes(true, &query, Some(link), notify);
        }
    }

    /// The SSH session beside QUIC was signed in to again: a run that
    /// failed, as one does that went quiet with the session before, opens
    /// on it. The rest go on as they are.
    pub fn side_back(&mut self, link: &SshLink, notify: &dyn Notify) {
        if self.deadline.is_some() {
            return;
        }
        if self.stats.as_ref().is_some_and(|run| run.state == "failed") {
            let generation = self.next_generation();
            if let Some(run) = self.stats.as_mut() {
                run.generation = generation;
                run.stats.restarted();
            }
            self.open_stats(Some(link));
            self.publish(notify);
        }
        if let Some(query) = self.processes.as_ref().filter(|run| run.state == "failed").map(|run| run.query.clone()) {
            self.processes(true, &query, Some(link), notify);
        }
    }

    /// The same core is about to dial a different host. Keep the page's
    /// requests, but never carry its readings or rate baselines across.
    pub fn forget_host(&mut self) {
        self.charts = None;
        self.deadline = None;
        if let Some(run) = &mut self.stats {
            run.stats = Stats::new(run.stats.interval);
            run.state = "waiting";
            run.reason = None;
            run.latency_ms = None;
        }
        if let Some(run) = &mut self.processes {
            run.reader = ProcessReader::default();
            run.opened = false;
        }
    }

    /// The connection went: the page says so, and keeps what it shows.
    pub fn disconnected(&mut self, notify: &dyn Notify) {
        // Finish a hidden run without restarting it on the next dial.
        // If already stopped, leave the charts' original expiry alone.
        if self.deadline.is_some() {
            self.stop(None);
            return;
        }
        if let Some(run) = self.stats.as_mut().filter(|run| run.state != "unsupported") {
            run.state = "disconnected";
            run.reason = None;
            self.publish(notify);
        }
        if let Some(run) = self.processes.as_mut().filter(|run| run.state != "unsupported") {
            run.state = "disconnected";
            self.publish_processes(notify);
        }
    }

    fn publish(&mut self, notify: &dyn Notify) {
        // A returning page gets the current sample in start().
        if self.deadline.is_some() {
            return;
        }
        self.revision += 1;
        let Some(run) = &self.stats else { return };
        let snapshot = run.stats.snapshot(run.state, run.reason.clone(), run.latency_ms, self.revision);
        if let Ok(json) = serde_json::to_string(&snapshot) {
            notify.on_published("monitor".into(), json);
        }
    }

    fn publish_processes(&mut self, notify: &dyn Notify) {
        self.revision += 1;
        let Some(run) = &self.processes else { return };
        let list = Processes {
            revision: self.revision,
            state: run.state,
            reason: run.reason.clone(),
            query: run.query.clone(),
            matched: run.reader.matched,
            total: run.reader.total,
            rows: run.reader.rows.clone(),
        };
        if let Ok(json) = serde_json::to_string(&list) {
            notify.on_published("monitor_processes".into(), json);
        }
    }
}

fn close(link: Option<&SshLink>, generation: u64) {
    if let Some(link) = link {
        link.monitor_close(generation);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    fn script_of(command: &str) -> bool {
        command.starts_with("/bin/sh -c '")
    }

    #[test]
    fn the_scripts_are_one_line_any_login_shell_reads_alike() {
        for command in [
            stats_command(None, 2),
            processes_command(None, 2, "it's \\ odd"),
            processes_command(None, 5, ""),
        ] {
            assert!(script_of(&command), "{command}");
            assert!(!command.contains('\n'), "csh refuses a newline in quotes");
            let mut quoted = false;
            let mut chars = command.chars();
            while let Some(c) = chars.next() {
                match c {
                    '\'' => quoted = !quoted,
                    // Between the quotes fish reads the one, and tcsh the other.
                    '\\' | '!' if quoted => panic!("{c} in quotes: {command}"),
                    '\\' => drop(chars.next()),
                    _ => {}
                }
            }
            assert!(!quoted, "{command}");
        }
    }

    #[test]
    fn a_search_reaches_the_host_as_one_quoted_word() {
        let command = processes_command(None, 2, "a'b; rm -rf /\u{7}");
        assert!(command.ends_with(" 'ab; rm -rf /'"), "{command}");
        // fish reads a backslash before a quote even inside single quotes:
        // neither reaches the host.
        let command = processes_command(None, 2, "x\\';touch /tmp/p;#");
        assert!(command.ends_with(" 'x;touch /tmp/p;#'"), "{command}");
        assert_eq!(clean_query(&"x".repeat(200)).len(), QUERY_MAX);
    }

    #[test]
    fn a_new_run_says_its_sensors_again_and_they_are_not_kept_twice() {
        let mut stats = Stats::new(2);
        let t0 = Instant::now();
        for _ in 0..3 {
            stats.restarted();
            feed(&mut stats, LINUX_INFO, t0);
        }
        assert_eq!(stats.sensors.len(), 2);
    }

    #[test]
    fn samples_keep_their_numbers_as_old_ones_go() {
        let mut stats = Stats::new(5);
        let t0 = Instant::now();
        feed(&mut stats, LINUX_INFO, t0);
        for n in 0..120u64 {
            let at = t0 + Duration::from_secs(5 * n);
            feed(&mut stats, &linux_sample(1000.0 + 5.0 * n as f64, 100 + n * 50, 900 + n * 50, 1000 * n, 0, 0, false), at);
        }
        let history = stats.snapshot("live", None, None, 1).history;
        // The first sample has no rate yet: 119 were kept, the oldest of
        // them dropped, and the rest still say which they were.
        assert!(history.first > 0, "{}", history.first);
        assert_eq!(history.first + history.t.len() as u64, 119);
    }

    #[test]
    fn samples_that_arrive_together_are_still_apart() {
        let mut stats = Stats::new(2);
        let t0 = Instant::now();
        feed(&mut stats, LINUX_INFO, t0);
        // Three samples two seconds apart on the host, read by the phone
        // within a millisecond after a stall.
        for (n, uptime) in [1000.0, 1002.0, 1004.0, 1006.0].into_iter().enumerate() {
            let at = t0 + Duration::from_secs(10) + Duration::from_micros(n as u64 * 300);
            let busy = 100 + n as u64 * 50;
            feed(&mut stats, &linux_sample(uptime, busy, 900 + n as u64 * 50, 1000 * n as u64, 0, 0, false), at);
        }
        let history = stats.snapshot("live", None, None, 1).history;
        assert_eq!(history.t.len(), 3);
        assert_eq!(history.first, 0);
        assert!(history.t.windows(2).all(|w| (w[1] - w[0] - 2.0).abs() < 0.01), "{:?}", history.t);
        assert_eq!(history.rx, vec![500.0, 500.0, 500.0]);

        // macOS gives whole-second host timestamps.
        let mut mac = Stats::new(2);
        feed(&mut mac, MAC_INFO, t0);
        feed(&mut mac, &mac_sample(2000, (6_000_000, 700_000), false), t0);
        feed(&mut mac, &mac_sample(2002, (6_400_000, 900_000), false), t0 + Duration::from_micros(10));
        let net = mac.now().unwrap().network.clone().expect("a rate, however close they came");
        assert_eq!((net.rx, net.tx), (200_000.0, 100_000.0));
        // Even one extra second belongs in the denominator.
        feed(&mut mac, &mac_sample(2005, (6_700_000, 900_000), false), t0 + Duration::from_micros(15));
        assert_eq!(mac.now().unwrap().network.as_ref().unwrap().rx, 100_000.0);
        feed(&mut mac, &mac_sample(2012, (7_400_000, 900_000), false), t0 + Duration::from_micros(20));
        assert_eq!(mac.now().unwrap().network.as_ref().unwrap().rx, 100_000.0);
    }

    #[test]
    fn mounts_merge_only_what_is_one_file_system() {
        let mount = |path: &str, used: u64, total: u64| Mount { path: path.into(), used, total };
        let kept = linux_mounts(vec![
            ("/dev/sdb1".into(), mount("/data1", 10, 4000)),
            ("/dev/sdc1".into(), mount("/data2", 10, 4000)),
            ("/dev/sda1".into(), mount("/", 500, 1000)),
            ("/home/me/.vault".into(), mount("/home/me/vault", 500, 1000)),
            ("/dev/sda1".into(), mount("/var/snap/x", 500, 1000)),
        ]);
        let paths: Vec<&str> = kept.iter().map(|m| m.path.as_str()).collect();
        assert_eq!(paths, vec!["/", "/data1", "/data2"]);
    }

    #[test]
    fn a_new_pace_closes_the_process_list_it_replaces() {
        let told = Arc::new(Told::default());
        let (link, mut rx) = crate::link::test_link_open();
        let mut monitor = Monitor::default();
        monitor.start(5, Some(&link), &told);
        monitor.processes(true, "", Some(&link), &told);
        let first = opened(&mut rx);
        let processes = first[1].0;
        monitor.start(7, Some(&link), &told);
        let next = opened(&mut rx);
        assert!(next.contains(&(processes, "close".to_string())), "{next:?}");
        assert!(next.iter().any(|(_, c)| c.ends_with(" sh 7 9 ''")), "{next:?}");
        assert_eq!(told.last("monitor")["interval"], 7);
    }

    #[test]
    fn intervals_are_the_ones_offered_and_a_run_lasts_about_a_minute() {
        assert_eq!(INTERVALS, [3, 5, 7]);
        assert_eq!(interval_of(60), 7);
        for (asked, seconds, samples) in [(1, 3, 20), (3, 3, 20), (4, 3, 20), (5, 5, 12), (6, 5, 12), (7, 7, 9)] {
            assert_eq!(interval_of(asked), seconds);
            assert!(stats_command(None, asked).ends_with(&format!(" sh {seconds} {samples}")));
            assert!(processes_command(None, asked, "")
                .ends_with(&format!(" sh {seconds} {samples} ''")));
        }
    }

    #[test]
    fn a_windows_computer_is_asked_in_words_its_shells_leave_alone() {
        let windows = Some(&Cli::Named);
        assert_eq!(
            stats_command(windows, 5),
            "thinkterm host stats --interval 5 --samples 12"
        );
        assert_eq!(
            processes_command(windows, 7, " "),
            "thinkterm host processes --interval 7 --samples 9"
        );
        assert_eq!(
            processes_command(windows, 3, "A&b"),
            "thinkterm host processes --interval 3 --samples 20 --find 612662"
        );
        // Any other is given the scripts, wherever its program is.
        let at = Cli::At("/opt/thinkterm".into());
        assert_eq!(stats_command(Some(&at), 5), stats_command(None, 5));
        assert_eq!(
            processes_command(Some(&at), 5, "x"),
            processes_command(None, 5, "x")
        );
    }

    fn feed(stats: &mut Stats, text: &str, at: Instant) -> usize {
        text.lines().filter(|line| stats.line_at(line, at)).count()
    }

    const LINUX_INFO: &str = "@linux\n@osid ubuntu\n@ip eth0 10.0.0.5/24\n@host box\n@kernel 6.8.0\n@arch x86_64\n@os \"Ubuntu 24.04 LTS\"\n@cpu Example(R)  Test   CPU\n@nics eth0\n@disks sda\n@sensor /sys/class/hwmon/hwmon0/temp1_input coretemp\n@sensor /sys/class/hwmon/hwmon1/temp1_input nvme\n";

    fn linux_sample(uptime: f64, busy: u64, idle: u64, rx: u64, tx: u64, sectors: u64, df: bool) -> String {
        let mut s = format!(
            "@t\n@f /proc/uptime\n{uptime} 100.0\n@f /proc/loadavg\n0.50 0.40 0.30 1/200 999\n@f /proc/stat\n\
             cpu  {busy} 0 0 {idle} 0 0 0 0 0 0\ncpu0 {busy} 0 0 {idle} 0 0 0 0 0 0\ncpu1 0 0 0 {idle2} 0 0 0 0 0 0\n\
             @f /proc/meminfo\nMemTotal:       8000000 kB\nMemFree:         1000000 kB\nMemAvailable:    5000000 kB\n\
             Buffers:          100000 kB\nCached:          2000000 kB\nSReclaimable:     100000 kB\nShmem:             50000 kB\n\
             SwapTotal:       1000000 kB\nSwapFree:         750000 kB\n\
             @f /proc/net/dev\n    lo: 999999 1 0 0 0 0 0 0 999999 1 0 0 0 0 0 0\n  eth0: {rx} 10 0 0 0 0 0 0 {tx} 10 0 0 0 0 0 0\n\
             docker0: 5000 1 0 0 0 0 0 0 5000 1 0 0 0 0 0 0\n\
             @f /proc/diskstats\n   8       0 sda 100 0 {sectors} 0 100 0 {sectors} 0 0 0 0\n\
             @f /sys/class/hwmon/hwmon0/temp1_input\n52000\n@f /sys/class/hwmon/hwmon1/temp1_input\n41500\n",
            idle2 = idle * 2,
        );
        if df {
            s.push_str(
                "@df\n/dev/sda1 1000000 400000 500000 45% /\n/dev/sda1 1000000 400000 500000 45% /var/snap/x\n\
                 /dev/sdb1 2000000 100000 1800000 6% /mnt/My Disk\n",
            );
        }
        s.push_str("@e\n");
        s
    }

    #[test]
    fn disk_rates_follow_the_devices_present_in_both_samples() {
        let mut stats = Stats::new(1);
        let at = Instant::now();
        for (n, extra) in [(0, "8 16 sdb 1 0 900 0 1 0 900"), (1, ""), (2, "8 32 sdc 1 0 800 0 1 0 800")] {
            let sectors = 100 + n * 20;
            let sample = format!("@t\n@f /proc/uptime\n{} 0\n@f /proc/diskstats\n8 0 sda 1 0 {sectors} 0 1 0 {sectors}\n{extra}\n@e", 100 + n);
            feed(&mut stats, &sample, at);
            if n > 0 {
                let disk = stats.now().unwrap().disk.as_ref().unwrap();
                assert_eq!((disk.read, disk.write), (10_240.0, 10_240.0));
            }
        }
    }

    #[test]
    fn linux_rates_come_from_the_hosts_own_clock() {
        let mut stats = Stats::new(2);
        let t0 = Instant::now();
        assert_eq!(feed(&mut stats, LINUX_INFO, t0), 0);
        assert_eq!(feed(&mut stats, &linux_sample(1000.0, 100, 900, 10_000, 4_000, 1_000, true), t0), 1);
        // The first sample has nothing to measure against.
        let first = stats.now().unwrap();
        assert!(first.cpu.is_none());
        assert_eq!(first.memory.as_ref().unwrap().used, 3_000_000 * 1024);
        // The phone's clock says 5 s; the host's says 2 s, and wins.
        let t1 = t0 + Duration::from_secs(5);
        assert_eq!(feed(&mut stats, &linux_sample(1002.0, 150, 950, 30_000, 8_000, 3_000, false), t1), 1);
        let now = stats.now().unwrap();
        let cpu = now.cpu.as_ref().unwrap();
        assert_eq!(cpu.total, 50.0);
        assert_eq!(cpu.cores, vec![[50.0, 0.0, 0.0, 0.0, 0.0], [0.0; 5]]);
        assert_eq!(now.network.as_ref().unwrap().interfaces[0].ip.as_deref(), Some("10.0.0.5/24"));
        let net = now.network.as_ref().unwrap();
        assert_eq!((net.rx, net.tx), (10_000.0, 2_000.0));
        // The loopback is left out; the bridge is no interface of its own.
        assert_eq!(net.interfaces.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), vec!["eth0"]);
        let disk = now.disk.as_ref().unwrap();
        assert_eq!((disk.read, disk.write), (512_000.0, 512_000.0));
        // The mounts from the sample that read them, each device once.
        assert_eq!(disk.mounts.len(), 2);
        assert_eq!(disk.mounts[0].path, "/");
        assert_eq!(disk.mounts[1].path, "/mnt/My Disk");
        assert_eq!(disk.mounts[0].total, 900_000 * 1024);
        let memory = now.memory.as_ref().unwrap();
        assert_eq!(memory.swap_used, 250_000 * 1024);
        assert_eq!(memory.cache, (100_000 + 2_000_000 + 100_000 - 50_000) * 1024);
        assert_eq!(now.temps, vec![Temp { name: "CPU".into(), celsius: 52.0 }, Temp { name: "NVMe".into(), celsius: 41.5 }]);
        assert_eq!(now.load, Some([0.5, 0.4, 0.3]));
        assert_eq!(now.uptime, Some(1002.0));
        let system = stats.system().unwrap();
        assert_eq!((system.os.as_str(), system.cpu_model.as_str(), system.cores), ("Ubuntu 24.04 LTS", "Example(R) Test CPU", 2));
        let snapshot = stats.snapshot("live", None, Some(20), 7);
        assert_eq!(snapshot.history.rx, vec![10_000.0]);
        // The load from the first sample on, ten seconds apart at most.
        assert_eq!(snapshot.load_history.one, vec![0.5]);
        assert!(snapshot.started_ms > 1_600_000_000_000);
        assert_eq!(snapshot.system.unwrap().os_id, "ubuntu");
    }

    #[test]
    fn a_host_started_again_starts_the_counts_over() {
        let mut stats = Stats::new(2);
        let t0 = Instant::now();
        feed(&mut stats, LINUX_INFO, t0);
        feed(&mut stats, &linux_sample(1000.0, 100, 900, 10_000, 4_000, 1_000, false), t0);
        feed(&mut stats, &linux_sample(5.0, 10, 90, 100, 100, 10, false), t0 + Duration::from_secs(2));
        assert!(stats.now().unwrap().cpu.is_none(), "no rate across a restart");
    }

    #[test]
    fn the_processors_stay_on_the_page_as_their_counts_begin_anew() {
        let mut stats = Stats::new(2);
        let t0 = Instant::now();
        feed(&mut stats, LINUX_INFO, t0);
        let mut used = |uptime: f64, busy: u64, idle: u64| {
            feed(
                &mut stats,
                &linux_sample(uptime, busy, idle, 10_000, 4_000, 1_000, false),
                t0,
            );
            stats.now().unwrap().cpu.as_ref().map(|cpu| cpu.total)
        };
        assert_eq!(used(1000.0, 1000, 9000), None, "one sample tells no share");
        assert_eq!(used(1002.0, 1050, 9050), Some(50.0));
        assert_eq!(used(1004.0, 10, 90), Some(50.0), "as it was last known");
        assert_eq!(used(1006.0, 35, 165), Some(25.0));
    }

    #[test]
    fn a_sample_cut_off_by_a_new_run_is_dropped() {
        let mut stats = Stats::new(2);
        let t0 = Instant::now();
        feed(&mut stats, LINUX_INFO, t0);
        let sample = linux_sample(1000.0, 100, 900, 10_000, 4_000, 1_000, false);
        let half = &sample[..sample.len() / 2];
        assert_eq!(feed(&mut stats, half, t0), 0);
        stats.restarted();
        assert_eq!(feed(&mut stats, "@e\n", t0), 0);
        assert!(stats.now().is_none());
    }

    #[test]
    fn a_containers_limit_stands_for_the_machine() {
        let mut stats = Stats::new(2);
        let t0 = Instant::now();
        feed(&mut stats, "@linux\n@container docker\n@cpumax 150000 100000\n", t0);
        feed(
            &mut stats,
            "@t\n@f /proc/meminfo\nMemTotal: 8000000 kB\nMemAvailable: 5000000 kB\n\
             @f /sys/fs/cgroup/memory.max\n1073741824\n@f /sys/fs/cgroup/memory.current\n536870912\n\
             @f /sys/fs/cgroup/memory.stat\ninactive_file 134217728\n@e\n",
            t0,
        );
        let memory = stats.now().unwrap().memory.clone().unwrap();
        assert!(memory.limited);
        assert_eq!(memory.total, 1 << 30);
        assert_eq!(memory.used, (512 - 128) << 20);
        let system = stats.system().unwrap();
        assert_eq!(system.container.as_deref(), Some("docker"));
        assert_eq!(system.cpu_limit, Some(1.5));
        // No limit: the machine's numbers.
        assert_eq!(cpu_limit("max 100000"), None);
        assert_eq!(cpu_limit("-1 100000"), None);
        assert_eq!(cpu_limit("1000 100000"), Some(0.01));
        assert_eq!(cpu_limit("25000 100000"), Some(0.25));
    }

    const MAC_INFO: &str = "@macos\n@host mac.local\n@kernel 24.1.0\n@arch arm64\n@os macOS 15.1\n@cpu Example Chip\n@ncpu 12\n@memsize 17179869184\n@boot 1000\n";

    fn mac_sample(now: u64, en0: (u64, u64), df: bool) -> String {
        let mut s = format!(
            "@t\n@now {now}\n@load {{ 2.15 2.06 2.01 }}\n@swap total = 2048.00M  used = 1024.00M  free = 1024.00M  (encrypted)\n\
             @vm\nMach Virtual Memory Statistics: (page size of 16384 bytes)\nPages free:                               10000.\n\
             Pages active:                            300000.\nPages inactive:                          290000.\n\
             Pages wired down:                        150000.\nPages purgeable:                          10000.\n\
             \"Translation faults\":                 123456789.\nFile-backed pages:                       200000.\n\
             Anonymous pages:                         390000.\nPages occupied by compressor:            100000.\n\
             @net\nlo0   16384 <Link#1>                        1234567     0  987654321  1234567     0  987654321     0\n\
             en0    1500 <Link#11>   aa:bb:cc:dd:ee:ff  5000000     0 {}  3000000     0  {}     0\n\
             utun0  1380 <Link#20>                        100     0      20000      200     0      30000     0\n",
            en0.0, en0.1
        );
        if df {
            s.push_str(
                "@df\n/dev/disk3s1s1   482797652  10663000 213467024     5%    /\n\
                 /dev/disk3s6     482797652   2097176 213467024     1%    /System/Volumes/VM\n\
                 /dev/disk3s5     482797652 254000000 213467024    55%    /System/Volumes/Data\n\
                 /dev/disk5s1      15000000   5000000  10000000    34%    /Volumes/USB Stick\n",
            );
        }
        s.push_str("@io\n   20.18     35  0.50     0.00      0  0.25   5  3 92  2.15 2.06 2.01\n@e\n");
        s
    }

    #[test]
    fn macos_reads_its_own_tools() {
        let mut stats = Stats::new(2);
        let t0 = Instant::now();
        feed(&mut stats, MAC_INFO, t0);
        feed(&mut stats, &mac_sample(2000, (6_000_000, 700_000), true), t0);
        feed(&mut stats, &mac_sample(2002, (6_400_000, 900_000), false), t0 + Duration::from_secs(2));
        let now = stats.now().unwrap();
        // The processors' share is iostat's, over its own wait.
        let cpu = now.cpu.as_ref().unwrap();
        assert_eq!((cpu.total, cpu.user, cpu.system), (8.0, 5.0, 3.0));
        assert!(cpu.cores.is_empty());
        let memory = now.memory.as_ref().unwrap();
        assert_eq!(memory.total, 16 << 30);
        assert_eq!(memory.used, (390_000 - 10_000 + 150_000 + 100_000) * 16384);
        assert_eq!(memory.cache, (200_000 + 10_000) * 16384);
        assert_eq!((memory.swap_total, memory.swap_used), (2048 << 20, 1024 << 20));
        let net = now.network.as_ref().unwrap();
        assert_eq!((net.rx, net.tx), (200_000.0, 100_000.0));
        assert_eq!(net.interfaces.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), vec!["en0"]);
        let disk = now.disk.as_ref().unwrap();
        assert!(disk.combined);
        assert_eq!(disk.read, 0.75 * 1_048_576.0);
        assert_eq!(disk.mounts.iter().map(|m| m.path.as_str()).collect::<Vec<_>>(), vec!["/", "/Volumes/USB Stick"]);
        assert_eq!(disk.mounts[0].used, 254_000_000 * 1024);
        assert_eq!(now.uptime, Some(1002.0));
        assert_eq!(now.load, Some([2.15, 2.06, 2.01]));
        assert_eq!(stats.system().unwrap().cores, 12);
    }

    #[test]
    fn no_more_processors_are_taken_in_than_a_machine_may_have() {
        // A Mac's count past the most is none.
        for (said, cores) in [("12", 12), ("2048", 2048), ("2049", 0), ("4294967295", 0), ("-1", 0)] {
            let mut stats = Stats::new(2);
            feed(&mut stats, &MAC_INFO.replace("@ncpu 12", &format!("@ncpu {said}")), Instant::now());
            assert_eq!(stats.system().unwrap().cores, cores, "{said}");
        }
        // Linux's lines: the total and each processor's up to the most.
        let sample = |busy: u64| {
            let mut s = format!("@t\n@f /proc/uptime\n{} 0\n@f /proc/stat\ncpu {busy} 0 0 100 0 0 0 0 0 0\n", 1000 + busy);
            for n in 0..CORES + 10 {
                s.push_str(&format!("cpu{n} {busy} 0 0 100 0 0 0 0 0 0\n"));
            }
            s + "@e\n"
        };
        let mut stats = Stats::new(2);
        let t0 = Instant::now();
        feed(&mut stats, LINUX_INFO, t0);
        feed(&mut stats, &sample(0), t0);
        feed(&mut stats, &sample(100), t0 + Duration::from_secs(2));
        assert_eq!(stats.system().unwrap().cores, CORES as u32);
        let cpu = stats.now().unwrap().cpu.clone().unwrap();
        assert_eq!((cpu.total, cpu.cores.len()), (100.0, CORES));
    }

    /// What a Windows computer's ThinkTerm prints (`thinkterm host stats`).
    const WINDOWS_INFO: &str = "@windows\n@osid windows\n@host PC-1\n@kernel 10.0.22631\n@arch x86_64\n@os Windows 11 Pro\n\
        @cpu Example(R)  CPU\n@nic Ethernet 2\n@addr 10.0.0.5/24 Ethernet 2\n@addr 192.168.50.1/28 vEthernet (Default Switch)\n";

    fn windows_sample(
        uptime: f64,
        user: u64,
        idle: u64,
        rx: u64,
        sectors: u64,
        df: bool,
    ) -> String {
        let mut s = format!(
            "@t\n@f /proc/uptime\n{uptime:.2}\n@f /proc/stat\ncpu {user} 0 100 {idle} 0 0 0 0\n\
             cpu0 {user} 0 100 {idle} 0 0 0 0\n@f /proc/meminfo\nMemTotal: 8000000 kB\nMemFree: 1000000 kB\n\
             MemAvailable: 5000000 kB\nCached: 4000000 kB\nSwapTotal: 1000000 kB\nSwapFree: 750000 kB\n\
             @f /proc/net/dev\nEthernet 2: {rx} 0 0 0 0 0 0 0 {rx} 0 0 0 0 0 0 0\n\
             vEthernet (Default Switch): {rx} 0 0 0 0 0 0 0 {rx} 0 0 0 0 0 0 0\n\
             @f /proc/diskstats\n0 0 C:\\ 0 0 {sectors} 0 0 0 {sectors}\n0 0 D:\\ 0 0 {sectors} 0 0 0 {sectors}\n"
        );
        if df {
            s.push_str(
                "@df\nD:\\ 1000000 400000 600000 40% D:\\\nC:\\ 1000000 400000 600000 40% C:\\\n\
                 C:\\My_Disk\\ 2000000 0 2000000 0% C:\\My Disk\\\n",
            );
        }
        s.push_str("@e\n");
        s
    }

    #[test]
    fn windows_tunnels_are_visible_but_never_counted_as_hardware() {
        for hardware in ["", "@nic Ethernet 2\n"] {
            let mut stats = Stats::new(5);
            let t0 = Instant::now();
            feed(
                &mut stats,
                &format!("@windows\n{hardware}@addr 10.1.2.3/24 tap VPN\n"),
                t0,
            );
            for n in 0..2 {
                let sample = windows_sample(1000.0 + n as f64, 100, 900, 100 + n * 40, 0, false)
                    .replace("vEthernet (Default Switch)", "tap VPN");
                feed(&mut stats, &sample, t0 + Duration::from_secs(n));
            }
            let net = stats.now().unwrap().network.as_ref().unwrap();
            let vpn = net.interfaces.iter().find(|i| i.name == "tap VPN").unwrap();
            assert_eq!(vpn.ip.as_deref(), Some("10.1.2.3/24"));
            assert_eq!(vpn.rx, 40.0);
            assert_eq!(net.rx, if hardware.is_empty() { 0.0 } else { 40.0 });
        }
    }

    #[test]
    fn windows_says_the_same_in_its_own_names() {
        let mut stats = Stats::new(5);
        let t0 = Instant::now();
        for _ in 0..2 {
            stats.restarted();
            feed(&mut stats, WINDOWS_INFO, t0);
        }
        assert_eq!(stats.nics, ["Ethernet 2"], "a new run says them again");
        feed(
            &mut stats,
            &windows_sample(1000.0, 100, 900, 10_000, 1_000, true),
            t0,
        );
        feed(
            &mut stats,
            &windows_sample(1002.0, 150, 950, 30_000, 3_000, false),
            t0,
        );
        let system = stats.system().unwrap();
        assert_eq!(
            (system.kind.as_str(), system.os_id.as_str(), system.cores),
            ("windows", "windows", 1)
        );
        assert_eq!(
            (system.kernel.as_str(), system.cpu_model.as_str()),
            ("10.0.22631", "Example(R) CPU")
        );
        let now = stats.now().unwrap();
        assert_eq!((now.uptime, now.load), (Some(1002.0), None));
        let cpu = now.cpu.as_ref().unwrap();
        assert_eq!((cpu.total, cpu.user, cpu.system), (50.0, 50.0, 0.0));
        assert_eq!((cpu.nice, cpu.iowait, cpu.steal), (None, None, None));
        let memory = now.memory.as_ref().unwrap();
        assert_eq!(
            (memory.used, memory.cache),
            (3_000_000 * 1024, 4_000_000 * 1024)
        );
        // What goes through a virtual switch goes through the card too, and
        // counts once.
        let network = now.network.as_ref().unwrap();
        assert_eq!((network.rx, network.tx), (10_000.0, 10_000.0));
        let interfaces: Vec<_> = network
            .interfaces
            .iter()
            .map(|i| (i.name.as_str(), i.ip.as_deref()))
            .collect();
        assert_eq!(
            interfaces,
            [
                ("Ethernet 2", Some("10.0.0.5/24")),
                ("vEthernet (Default Switch)", Some("192.168.50.1/28"))
            ]
        );
        // Two drives with the same numbers are two drives.
        let disk = now.disk.as_ref().unwrap();
        assert_eq!((disk.read, disk.combined), (1_024_000.0, false));
        assert_eq!(
            disk.mounts
                .iter()
                .map(|m| m.path.as_str())
                .collect::<Vec<_>>(),
            ["C:\\", "C:\\My Disk\\", "D:\\"]
        );
        assert_eq!(disk.mounts[0].total, 1_000_000 * 1024);

        let mut reader = ProcessReader::default();
        for line in ["@p 1 200", "4242 -1.0 2048 NETWORK\u{a0}SERVICE My App.exe"] {
            assert!(!reader.line(line));
        }
        assert!(reader.line("@e"));
        let row = &reader.rows[0];
        assert_eq!(
            (row.user.as_str(), row.name.as_str(), row.cpu),
            ("NETWORK\u{a0}SERVICE", "My App.exe", None)
        );
    }

    #[test]
    fn a_system_the_script_does_not_know_says_so() {
        let mut stats = Stats::new(2);
        stats.line("@unsupported FreeBSD");
        assert_eq!(stats.unsupported(), Some("FreeBSD"));
        let mut reader = ProcessReader::default();
        reader.line("@unsupported FreeBSD");
        assert_eq!(reader.unsupported(), Some("FreeBSD"));
    }

    #[test]
    fn process_lists_keep_names_with_spaces_and_new_programs_have_no_share_yet() {
        let mut reader = ProcessReader::default();
        for line in ["@p 3 812", "12 4.0 2048 me Web Content", "7 -1.0 100 1001 (sd-pam)", "1 12.5 4096 root systemd", "garbage"] {
            assert!(!reader.line(line));
        }
        assert!(reader.line("@e"));
        assert_eq!((reader.matched, reader.total), (3, 812));
        let names: Vec<&str> = reader.rows.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["systemd", "Web Content", "(sd-pam)"]);
        assert_eq!(reader.rows[2].cpu, None);
        assert_eq!(reader.rows[1].user, "me");
        assert_eq!(reader.rows[2].user, "1001");
        assert_eq!(reader.rows[0].mem, 4096 * 1024);
    }

    #[test]
    fn gpus_say_their_fans_power_and_programs_by_name() {
        let mut stats = Stats::new(2);
        let t0 = Instant::now();
        feed(&mut stats, "@linux\n@gpudriver 100.20.03\n@cuda 10.1\n", t0);
        feed(
            &mut stats,
            "@t\n@gpu\nExample GPU, 35, 900, 16000, 60, [N/A], 123.45, 250.00, GPU-a\n\
             Example GPU, 0, 12000, 16000, 52, 30, 27.46, 250.00, GPU-b\n\
             @gpuapps\ndevice unavailable\nGPU-a, 4242, 400, /opt/example/bin/worker\nGPU-b, 7, [N/A], python3\n@e\n",
            t0,
        );
        let gpus = &stats.now().unwrap().gpus;
        assert_eq!(
            (gpus[0].fan, gpus[0].power, gpus[0].power_limit),
            (None, Some(123.45), Some(250.0))
        );
        assert_eq!(
            gpus[0].processes,
            vec![GpuProcess {
                pid: 4242,
                name: "worker".into(),
                mem: Some(400 << 20)
            }]
        );
        assert_eq!(gpus[1].fan, Some(30.0));
        assert_eq!(
            (gpus[1].processes[0].name.as_str(), gpus[1].processes[0].mem),
            ("python3", None)
        );
        // The programs stay between the samples that read them.
        feed(&mut stats, "@t\n@gpu\nX, 1, 1, 2, 3, 4, 5, 6, GPU-a\n@e\n", t0);
        assert_eq!(stats.now().unwrap().gpus[0].processes.len(), 1);
        let system = stats.system().unwrap();
        assert_eq!((system.gpu_driver.as_deref(), system.cuda.as_deref()), (Some("100.20.03"), Some("10.1")));
    }

    #[test]
    fn each_gpu_charts_its_use_and_memory_by_its_id() {
        let mut stats = Stats::new(2);
        let t0 = Instant::now();
        feed(&mut stats, "@linux\n", t0);
        let samples = [
            // The first sample has no rates yet: no point on any chart.
            "Example GPU, 10, 1000, 16000, 40, 30, 50, 250, GPU-a\nExample GPU, 20, 8000, 16000, 40, 30, 50, 250, GPU-b\n",
            "Example GPU, 30, 4000, 16000, 40, 30, 50, 250, GPU-a\nExample GPU, [N/A], 8000, 16000, 40, 30, 50, 250, GPU-b\n",
            // GPU-a has gone (fallen off the bus) and GPU-c has come.
            "Example GPU, 40, 12000, 16000, 40, 30, 50, 250, GPU-b\nExample GPU, 50, 0, 0, 40, 30, 50, 250, GPU-c\n",
        ];
        for (n, rows) in samples.iter().enumerate() {
            feed(&mut stats, &format!("@t\n@gpu\n{rows}@e\n"), t0 + Duration::from_secs(2 * n as u64));
        }
        let history = stats.snapshot("live", None, None, 1).history;
        assert_eq!(history.t.len(), 2);
        assert_eq!(
            history.gpus,
            vec![
                GpuHistory { util: vec![None, Some(40.0)], mem: vec![Some(50.0), Some(75.0)] },
                GpuHistory { util: vec![None, Some(50.0)], mem: vec![None, None] },
            ]
        );
        assert_eq!(stats.gpu_tracks.len(), 2, "the gone card's chart went with it");
        let json = serde_json::to_value(&history).unwrap();
        assert_eq!(json["gpus"][0]["util"], serde_json::json!([null, 40.0]));

        // As old samples go, each chart keeps one point per sample.
        for n in 3..200u64 {
            let rows = format!("Example GPU, {}, 12000, 16000, 40, 30, 50, 250, GPU-b\n", n % 100);
            feed(&mut stats, &format!("@t\n@gpu\n{rows}@e\n"), t0 + Duration::from_secs(2 * n));
        }
        let history = stats.snapshot("live", None, None, 2).history;
        assert!(history.t.len() < 197, "{}", history.t.len());
        assert_eq!(history.gpus.len(), 1);
        assert_eq!(history.gpus[0].util.len(), history.t.len());
        assert_eq!(history.gpus[0].util.last(), Some(&Some(99.0)));
        assert_eq!(stats.gpu_tracks[0].1.len(), history.t.len());
    }

    #[test]
    fn macos_masks_become_prefixes() {
        assert_eq!(prefix_of_mask("0xffffff00"), Some(24));
        assert_eq!(prefix_of_mask("0xffff0000"), Some(16));
        assert_eq!(prefix_of_mask("0xff00ff00"), None);
        let mut stats = Stats::new(2);
        stats.line("@macos");
        stats.line("@ip en0 192.168.1.5 0xffffff00");
        assert_eq!(stats.ips, vec![("en0".to_string(), "192.168.1.5/24".to_string())]);
    }

    #[test]
    fn sensors_have_names_a_person_knows() {
        let read = vec![
            ("nvme".to_string(), 40.0),
            ("coretemp".to_string(), 60.0),
            ("nvme".to_string(), 45.0),
            ("acpitz".to_string(), 0.0),
            ("weird".to_string(), 500.0),
        ];
        let names: Vec<String> = temps(&read).into_iter().map(|t| t.name).collect();
        assert_eq!(names, vec!["CPU", "NVMe", "NVMe 2"]);
    }

    /// What the shell was told, by key.
    #[derive(Default)]
    struct Told(Mutex<Vec<(String, String)>>);

    impl Notify for Arc<Told> {
        fn on_frame_needed(&self) {}
        fn on_status(&self, _: String) {}
        fn on_log(&self, _: String) {}
        fn on_title(&self, _: String) {}
        fn on_change(&self) {}
        fn on_clipboard(&self, _: String) {}
        fn on_focus_input(&self) {}
        fn on_ime_anchor(&self, _: f64, _: f64, _: f64, _: f64) {}
        fn on_host_key_required(&self, _: String, _: String, _: bool, _: String) {}
        fn on_host_key_changed(&self, _: String, _: String, _: String, _: bool) {}
        fn on_published(&self, key: String, value: String) {
            self.0.lock().unwrap().push((key, value));
        }
        fn on_bell(&self) {}
        fn on_preview(&self, _: u32, _: String) {}
    }

    impl Told {
        fn last(&self, key: &str) -> serde_json::Value {
            let told = self.0.lock().unwrap();
            let (_, json) = told.iter().rev().find(|(k, _)| k == key).expect("told");
            serde_json::from_str(json).unwrap()
        }
    }

    fn opened(rx: &mut tokio::sync::mpsc::UnboundedReceiver<crate::ssh::Out>) -> Vec<(u64, String)> {
        let mut out = Vec::new();
        while let Ok(msg) = rx.try_recv() {
            match msg {
                crate::ssh::Out::MonitorOpen { generation, watch } => {
                    out.push((generation, watch.command(None)))
                }
                crate::ssh::Out::MonitorClose(generation) => out.push((generation, "close".into())),
                _ => {}
            }
        }
        out
    }

    #[test]
    fn the_page_opens_and_closes_its_channels_and_says_how_they_stand() {
        let told = Arc::new(Told::default());
        let (link, mut rx) = crate::link::test_link_open();
        let mut monitor = Monitor::default();
        monitor.start(5, Some(&link), &told);
        let asked = opened(&mut rx);
        assert_eq!(asked.len(), 1);
        assert!(asked[0].1.ends_with(" sh 5 12"));
        let stats = asked[0].0;
        assert_eq!(told.last("monitor")["state"], "starting");

        monitor.processes(true, "Nginx", Some(&link), &told);
        let asked = opened(&mut rx);
        assert_eq!(asked.len(), 1);
        assert!(asked[0].1.ends_with(" 'nginx'"));
        let processes = asked[0].0;
        monitor.lines(processes, vec!["@p 1 9".into(), "5 1.0 10 www-data nginx".into(), "@e".into()], &told);
        assert_eq!(told.last("monitor_processes")["rows"][0]["name"], "nginx");

        // The same again is no new channel.
        monitor.processes(true, "nginx", Some(&link), &told);
        monitor.start(5, Some(&link), &told);
        assert!(opened(&mut rx).is_empty());

        // Lines of a channel no longer wanted are nobody's.
        monitor.lines(999, vec!["@linux".into()], &told);
        monitor.lines(stats, LINUX_INFO.lines().map(str::to_string).collect(), &told);
        monitor.lines(stats, linux_sample(1.0, 1, 1, 1, 1, 1, false).lines().map(str::to_string).collect(), &told);
        assert_eq!(told.last("monitor")["state"], "live");
        assert_eq!(told.last("monitor")["system"]["host"], "box");

        monitor.disconnected(&told);
        assert_eq!(told.last("monitor")["state"], "disconnected");
        monitor.connected(&link, &told);
        let asked: Vec<_> = opened(&mut rx).into_iter().filter(|(_, c)| c != "close").collect();
        assert_eq!(asked.len(), 2, "{asked:?}");
        assert_eq!(told.last("monitor")["state"], "starting");

        monitor.ended(asked[0].0, "refused".into(), &told);
        assert_eq!(told.last("monitor")["state"], "failed");
        assert_eq!(told.last("monitor")["reason"], "refused");
        // Asked again, a failed page tries again.
        monitor.start(5, Some(&link), &told);
        let again = opened(&mut rx);
        assert_eq!(again.len(), 2, "{again:?}");
        assert_eq!(again[0].1, "close");

        monitor.stop(Some(&link));
        let closed = opened(&mut rx);
        assert_eq!(closed.iter().filter(|(_, c)| c == "close").count(), 2);
    }

    #[test]
    fn a_short_visit_away_keeps_sampling_without_a_process_list_or_page_updates() {
        let told = Arc::new(Told::default());
        let (link, mut rx) = crate::link::test_link_open();
        let mut monitor = Monitor::default();
        monitor.start(5, Some(&link), &told);
        monitor.processes(true, "", Some(&link), &told);
        let channels = opened(&mut rx);
        let stats = channels[0].0;
        monitor.lines(stats, LINUX_INFO.lines().map(str::to_string).collect(), &told);
        let sample = |n| linux_sample(5.0 * n as f64, n, n, n, 0, 0, false).lines().map(str::to_string).collect();
        monitor.lines(stats, sample(1), &told);
        let before = told.last("monitor");
        monitor.leave(Some(&link));
        let due = monitor.deadline().unwrap();
        monitor.leave(Some(&link));
        monitor.processes(true, "", Some(&link), &told);
        assert_eq!(monitor.deadline(), Some(due));
        assert_eq!(opened(&mut rx), [(channels[1].0, "close".to_string())]);
        monitor.lines(stats, sample(2), &told);
        monitor.lines(stats, sample(3), &told);
        assert_eq!(told.last("monitor"), before);

        monitor.start(5, Some(&link), &told);
        assert!(monitor.deadline().is_none());
        assert!(opened(&mut rx).is_empty());
        assert_eq!(told.last("monitor")["history"]["t"].as_array().unwrap().len(), 2);

        monitor.leave(Some(&link));
        monitor.expire(Some(&link));
        assert_eq!(opened(&mut rx), [(stats, "close".to_string())]);
        monitor.start(5, Some(&link), &told);
        let reopened = opened(&mut rx);
        assert_eq!(reopened.len(), 1);
        let resumed = told.last("monitor");
        assert_eq!(resumed["history"]["t"].as_array().unwrap().len(), 2);
        assert_eq!(resumed["started_ms"], before["started_ms"]);
        assert!(resumed["now"].is_null());
        assert!(monitor.stats.as_ref().unwrap().stats.before.is_none());
        let stats = reopened[0].0;
        monitor.lines(stats, LINUX_INFO.lines().map(str::to_string).collect(), &told);
        monitor.lines(stats, sample(4), &told);
        let warming = told.last("monitor");
        assert_eq!(warming["history"]["t"], resumed["history"]["t"]);
        assert_eq!(warming["now"]["rates_pending"], true);
        assert!(warming["now"]["cpu"].is_null() && warming["now"]["network"].is_null());
        monitor.lines(stats, sample(5), &told);
        assert_eq!(told.last("monitor")["now"]["rates_pending"], false);
        monitor.stop(Some(&link));
        monitor.expire(Some(&link));
        assert!(monitor.charts.is_none() && monitor.deadline().is_none());
    }

    #[test]
    fn restoring_charts_counts_sleep_even_when_instant_did_not_advance() {
        let told = Arc::new(Told::default());
        let (link, mut rx) = crate::link::test_link_open();
        let mut monitor = Monitor::default();
        monitor.start(5, Some(&link), &told);
        let stats = opened(&mut rx)[0].0;
        let sample = |n| linux_sample(5.0 * n as f64, n, n, n, 0, 0, false).lines().map(str::to_string).collect();
        monitor.lines(stats, sample(1), &told);
        monitor.lines(stats, sample(2), &told);
        monitor.stop(Some(&link));
        opened(&mut rx);

        // Ten minutes passed only on the wall clock. Load still fits,
        // but the rate samples must be gone even before the next reading.
        monitor.charts.as_mut().unwrap().started_ms -= 600_000;
        monitor.start(5, Some(&link), &told);
        let resumed = told.last("monitor");
        assert!(resumed["history"]["t"].as_array().unwrap().is_empty());
        assert_eq!(resumed["load_history"]["t"].as_array().unwrap().len(), 1);
        let stats = opened(&mut rx)[0].0;
        monitor.lines(stats, sample(3), &told);
        monitor.lines(stats, sample(4), &told);
        let live = told.last("monitor");
        assert!(live["history"]["t"][0].as_f64().unwrap() >= 605.0);
        assert!(live["load_history"]["t"][1].as_f64().unwrap() >= 600.0);

        monitor.stop(Some(&link));
        monitor.charts.as_mut().unwrap().started_ms -= 3_700_000;
        assert!(monitor.deadline().unwrap() <= Instant::now());
        // A start command may arrive before the core checks its timers.
        monitor.start(5, Some(&link), &told);
        let fresh = told.last("monitor");
        assert!(fresh["history"]["t"].as_array().unwrap().is_empty());
        assert!(fresh["load_history"]["t"].as_array().unwrap().is_empty());
        assert_eq!(fresh["history"]["first"], 0);
    }

    fn sampled_monitor(link: &SshLink, told: &dyn Notify) -> Monitor {
        let mut monitor = Monitor::default();
        monitor.start(5, Some(link), told);
        let generation = monitor.stats.as_ref().unwrap().generation;
        for n in 1..=2 {
            let sample = linux_sample(5.0 * n as f64, n, n, n, 0, 0, false);
            monitor.lines(generation, sample.lines().map(str::to_string).collect(), told);
        }
        monitor
    }

    #[test]
    fn a_hidden_disconnect_keeps_the_charts_but_never_reopens_the_channels() {
        for background in [false, true] {
            let told = Arc::new(Told::default());
            let (link, mut rx) = crate::link::test_link_open();
            let mut monitor = sampled_monitor(&link, &told);
            let stats = opened(&mut rx)[0].0;
            let live = told.last("monitor");
            assert_eq!(live["history"]["t"].as_array().unwrap().len(), 1);

            if background {
                monitor.stop(Some(&link));
                assert_eq!(opened(&mut rx), [(stats, "close".to_string())]);
            } else {
                monitor.leave(Some(&link));
            }
            monitor.disconnected(&told);
            let expiry = monitor.deadline().unwrap();
            // A fresh dial disconnects the old link again.
            monitor.disconnected(&told);
            monitor.connected(&link, &told);
            assert_eq!(monitor.deadline(), Some(expiry));
            assert!(opened(&mut rx).is_empty());
            assert!(monitor.stats.is_none());
            monitor.start(5, Some(&link), &told);
            assert_eq!(opened(&mut rx).len(), 1);
            let resumed = told.last("monitor");
            assert_eq!(resumed["history"], live["history"]);
            assert_eq!(resumed["load_history"], live["load_history"]);
            assert_eq!(resumed["started_ms"], live["started_ms"]);
            assert!(resumed["now"].is_null());
        }
    }

    #[test]
    fn a_different_host_gets_neither_cached_nor_restored_samples() {
        for reopen in [false, true] {
            let told = Arc::new(Told::default());
            let (link, mut rx) = crate::link::test_link_open();
            let mut monitor = sampled_monitor(&link, &told);
            opened(&mut rx);
            monitor.stop(Some(&link));
            opened(&mut rx);
            assert!(monitor.charts.is_some());
            if reopen {
                monitor.start(5, None, &told);
            }
            monitor.disconnected(&told);
            monitor.forget_host();
            assert!(monitor.charts.is_none() && monitor.deadline().is_none());
            monitor.connected(&link, &told);
            if !reopen {
                assert!(opened(&mut rx).is_empty());
                monitor.start(5, Some(&link), &told);
            }
            assert_eq!(opened(&mut rx).len(), 1);
            let fresh = told.last("monitor");
            assert!(fresh["history"]["t"].as_array().unwrap().is_empty());
            assert!(fresh["load_history"]["t"].as_array().unwrap().is_empty());
            assert_eq!(fresh["history"]["first"], 0);
        }
    }

    #[test]
    fn background_stops_immediately_and_reconnecting_does_not_revive_a_hidden_page() {
        let told = Arc::new(Told::default());
        let (link, mut rx) = crate::link::test_link_open();
        let mut monitor = Monitor::default();
        monitor.start(5, Some(&link), &told);
        let stats = opened(&mut rx)[0].0;
        monitor.leave(Some(&link));
        monitor.stop(Some(&link));
        assert_eq!(opened(&mut rx), [(stats, "close".to_string())]);
        assert!(monitor.stats.is_none());
        monitor.start(5, Some(&link), &told);
        opened(&mut rx);
        monitor.leave(Some(&link));
        monitor.disconnected(&told);
        monitor.connected(&link, &told);
        assert!(opened(&mut rx).is_empty());
        assert!(monitor.deadline().is_none());

        // The connection went first, then the page.
        monitor.start(5, Some(&link), &told);
        opened(&mut rx);
        monitor.disconnected(&told);
        monitor.leave(None);
        monitor.connected(&link, &told);
        assert!(opened(&mut rx).is_empty());
        assert!(monitor.stats.is_none());
        monitor.start(5, Some(&link), &told);
        assert_eq!(opened(&mut rx).len(), 1);
    }

    #[test]
    fn with_no_connection_the_page_waits_for_one() {
        let told = Arc::new(Told::default());
        let mut monitor = Monitor::default();
        monitor.start(5, None, &told);
        assert_eq!(told.last("monitor")["state"], "waiting");
        assert_eq!(told.last("monitor")["interval"], 5);
    }

    #[test]
    fn a_process_list_asked_before_the_stats_waits_for_them() {
        let told = Arc::new(Told::default());
        let (link, mut rx) = crate::link::test_link_open();
        let mut monitor = Monitor::default();
        monitor.processes(true, "sshd", Some(&link), &told);
        assert!(opened(&mut rx).is_empty(), "nothing runs without the page");
        assert_eq!(told.last("monitor_processes")["state"], "waiting");
        monitor.start(5, Some(&link), &told);
        let asked = opened(&mut rx);
        assert_eq!(asked.len(), 2, "{asked:?}");
        assert!(asked[1].1.ends_with(" sh 5 12 'sshd'"));
        assert_eq!(told.last("monitor_processes")["state"], "starting");
        // Gone with the page.
        monitor.stop(Some(&link));
        assert!(monitor.processes.is_none());
    }

    #[test]
    fn a_run_that_failed_opens_again_once_the_session_beside_quic_is_back() {
        let told = Arc::new(Told::default());
        let (link, mut rx) = crate::link::test_link_open();
        let mut monitor = Monitor::default();
        monitor.start(5, Some(&link), &told);
        monitor.processes(true, "sshd", Some(&link), &told);
        let asked = opened(&mut rx);
        assert_eq!(asked.len(), 2, "{asked:?}");
        let (stats, processes) = (asked[0].0, asked[1].0);
        monitor.lines(stats, LINUX_INFO.lines().map(str::to_string).collect(), &told);
        monitor.lines(stats, linux_sample(1.0, 1, 1, 1, 1, 1, false).lines().map(str::to_string).collect(), &told);
        assert_eq!(told.last("monitor")["state"], "live");

        // The process list went quiet with the session before: it opens
        // again on the next, and the stats that go on are left alone.
        monitor.ended(processes, "the host did not finish a monitor sample in time".into(), &told);
        assert_eq!(told.last("monitor_processes")["state"], "failed");
        monitor.side_back(&link, &told);
        let again: Vec<_> = opened(&mut rx).into_iter().filter(|(_, c)| c != "close").collect();
        assert_eq!(again.len(), 1, "{again:?}");
        assert!(again[0].1.ends_with(" sh 5 12 'sshd'"), "{again:?}");
        assert_eq!(told.last("monitor_processes")["state"], "starting");
        assert_eq!(told.last("monitor")["state"], "live");

        // The stats too, once they failed.
        monitor.ended(stats, "the host ended the server status".into(), &told);
        monitor.side_back(&link, &told);
        let again: Vec<_> = opened(&mut rx).into_iter().filter(|(_, c)| c != "close").collect();
        assert_eq!(again.len(), 1, "{again:?}");
        assert!(again[0].1.ends_with(" sh 5 12"), "{again:?}");
        assert_eq!(told.last("monitor")["state"], "starting");

        // Nothing failed: nothing opens.
        monitor.side_back(&link, &told);
        assert!(opened(&mut rx).is_empty());
    }

    /// The scripts themselves, on this machine.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_linux_scripts_run_here() {
        let run = |script: &str, args: &[&str]| {
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(script)
                .arg("sh")
                .args(args)
                .output()
                .expect("running /bin/sh");
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8(out.stdout).unwrap()
        };
        let mut stats = Stats::new(1);
        let said = run(&one_line(STATS), &["1", "2"]);
        let t0 = Instant::now();
        let mut samples = 0;
        for (n, line) in said.lines().enumerate() {
            samples += stats.line_at(line, t0 + Duration::from_millis(n as u64)) as usize;
        }
        assert_eq!(samples, 2, "{said}");
        let now = stats.now().unwrap();
        let system = stats.system().unwrap();
        assert_eq!(system.kind, "linux");
        assert!(system.cores > 0);
        let cpu = now.cpu.as_ref().expect("a processor share");
        assert_eq!(cpu.cores.len() as u32, system.cores);
        assert!((0.0..=100.0).contains(&cpu.total));
        let memory = now.memory.as_ref().unwrap();
        assert!(memory.total > 0 && memory.used <= memory.total);
        assert!(now.uptime.unwrap() > 0.0);

        let procs = one_line(PROCS)
            .replace("k=TOP", "k=5")
            .replace("LINUX SHOW", &one_line(&format!("{PROCS_LINUX}{PROCS_SHOW}")))
            .replace("MAC SHOW", &one_line(&format!("{PROCS_MAC}{PROCS_SHOW}")));
        let mut reader = ProcessReader::default();
        let listed = run(&procs, &["1", "1", ""]).lines().filter(|line| reader.line(line)).count();
        assert_eq!(listed, 1);
        assert!(!reader.rows.is_empty() && reader.rows.len() <= 10);
        assert!(reader.total >= reader.matched && reader.matched > 0);
        // A search no program matches lists none.
        let mut none = ProcessReader::default();
        run(&procs, &["1", "1", "no such program anywhere"]).lines().for_each(|line| {
            none.line(line);
        });
        assert!(none.rows.is_empty());
        assert_eq!(none.matched, 0);
    }
}
