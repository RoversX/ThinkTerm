//! `thinkterm wireguard`: plain WireGuard tunnels for ThinkTerm's own SSH
//! connections, from a standard `.conf`. The mux server keeps them running
//! in `thinkterm-tailnet`, beside the tailnet's node; this command only
//! changes the settings it follows and reads back what it reports. A host
//! selects a tunnel by name: `thinkterm_network wireguard` and
//! `thinkterm_wireguard <name>` in its SSH options, or Remote Hosts.

use anyhow::{bail, Context};
use clap::{Parser, Subcommand};
use std::io::Read;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use thinkterm_wireguard::config::{public_key_of, Key};
use thinkterm_wireguard::report::{unix_now, SESSION_LIFETIME_SECS};
use thinkterm_wireguard::{settings, Report, Summary, TunnelState};

#[derive(Debug, Parser, Clone)]
pub struct WireguardCommand {
    #[command(subcommand)]
    sub: Sub,
}

#[derive(Debug, Subcommand, Clone)]
enum Sub {
    /// Keep a WireGuard configuration (a wg-quick .conf) as a tunnel, and
    /// turn it on
    ///
    /// Scripts in it (PostUp and the like) never run, and DNS is not used:
    /// the tunnel carries ThinkTerm's own connections, and routes nothing
    /// for the system
    Import {
        /// The .conf file; - reads it from standard input
        file: PathBuf,
        /// The name hosts select it by; the file's name without .conf when
        /// not given
        #[arg(long)]
        name: Option<String>,
        /// Replace a tunnel of the same name
        #[arg(long)]
        replace: bool,
        /// Keep it off until `thinkterm wireguard up`
        #[arg(long)]
        off: bool,
    },
    /// List the tunnels, whether each is on and whether its servers answer
    List,
    /// Show a tunnel in full: its keys, servers and what they last did
    Status { name: Option<String> },
    /// Turn a tunnel on, and wait until its server answers
    Up { name: String },
    /// Turn a tunnel off
    Down { name: String },
    /// Forget a tunnel
    Remove { name: String },
    /// Print a tunnel's configuration as a .conf, its private key and
    /// preshared keys left out unless --secrets is given
    Export {
        name: String,
        /// Include the private key and the preshared keys: whoever has
        /// them is this tunnel to its server. Never to the screen: with
        /// --output, or into a pipe or a file
        #[arg(long)]
        secrets: bool,
        /// Write it to this new file, readable by you alone, rather than
        /// to standard output
        #[arg(long, short)]
        output: Option<PathBuf>,
    },
    /// Make a key pair: the private key for a .conf's [Interface], the
    /// public key for its server. The private key goes into a pipe, or with
    /// --output into a new file; it is not shown on the screen
    Genkey {
        /// Write the pair to this new file, readable by you alone, and show
        /// the public key
        #[arg(long, short)]
        output: Option<PathBuf>,
    },
}

/// How long `up` waits for a server to answer.
const UP_WAIT: Duration = Duration::from_secs(20);

impl WireguardCommand {
    pub fn run(&self) -> anyhow::Result<()> {
        if !thinkterm_wireguard::SUPPORTED {
            bail!("WireGuard tunnels are not supported on this platform");
        }
        match &self.sub {
            Sub::Import {
                file,
                name,
                replace,
                off,
            } => import(file, name.as_deref(), *replace, !*off),
            Sub::List => list(),
            Sub::Status { name } => status(name.as_deref()),
            Sub::Up { name } => {
                let (revision, config_revision) = settings::bring_up(name)?;
                wait_until_up(name, revision, config_revision)
            }
            Sub::Down { name } => {
                settings::set_enabled(name, false)?;
                println!("{name} is off.");
                Ok(())
            }
            Sub::Remove { name } => {
                settings::remove(name)?;
                println!("{name} is forgotten.");
                Ok(())
            }
            Sub::Export {
                name,
                secrets,
                output,
            } => export(name, *secrets, output.as_deref()),
            Sub::Genkey { output } => genkey(output.as_deref()),
        }
    }
}

fn import(file: &PathBuf, name: Option<&str>, replace: bool, enabled: bool) -> anyhow::Result<()> {
    let text = if file.as_os_str() == "-" {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .context("reading the configuration from standard input")?;
        text
    } else {
        std::fs::read_to_string(file).with_context(|| format!("reading {}", file.display()))?
    };
    let name = match name {
        Some(name) => name.to_string(),
        None if file.as_os_str() == "-" => bail!("--name is needed with -"),
        None => settings::name_from_file(file),
    };
    let imported = settings::import(&name, &text, enabled, replace)?;
    for line in &imported.ignored {
        println!("Note: {line}.");
    }
    let summary = &imported.summary;
    println!(
        "{} {name}. Its public key, for the server: {}",
        if imported.replaced {
            "Replaced"
        } else {
            "Kept"
        },
        summary.public_key
    );
    if summary.carries_everything() {
        println!(
            "It carries every address (AllowedIPs 0.0.0.0/0 or ::/0): only the hosts that \
             select it go through it."
        );
    }
    println!(
        "A host goes through it once it selects it: in Remote Hosts (Network: WireGuard), \
         or for a host in ~/.ssh/config with `thinkterm_network wireguard` and \
         `thinkterm_wireguard {name}` in its block."
    );
    if !enabled {
        return Ok(());
    }
    wait_until_up(&name, summary.revision, summary.config_revision)
}

/// One line on how the tunnel's servers are doing.
fn how(summary: &Summary, report: Option<&Report>) -> String {
    if summary.unreadable {
        return "unreadable: import it again".to_string();
    }
    if !summary.enabled {
        return "off".to_string();
    }
    let Some(tunnel) = report.and_then(|report| report.for_summary(summary)) else {
        return "on, not running (no mux server is, or its thinkterm-tailnet is not)".to_string();
    };
    match &tunnel.state {
        TunnelState::Starting => "starting".to_string(),
        TunnelState::Failed { error } => format!("not running: {error}"),
        TunnelState::HeldElsewhere => "held by another ThinkTerm process".to_string(),
        TunnelState::Running => {
            let answered = tunnel.peers.iter().filter(|peer| peer.answered()).count();
            if !tunnel.peers.is_empty() && answered == tunnel.peers.len() {
                "up".to_string()
            } else if let Some(problem) = tunnel.peers.iter().find_map(|peer| peer.problem.clone())
            {
                format!("on, {problem}")
            } else {
                "on, waiting for its server to answer".to_string()
            }
        }
    }
}

fn list() -> anyhow::Result<()> {
    let tunnels = thinkterm_wireguard::load_summary()?;
    if tunnels.is_empty() {
        println!("No tunnels. `thinkterm wireguard import <file.conf>` keeps one.");
        return Ok(());
    }
    let report = thinkterm_wireguard::read_live_report();
    let width = tunnels
        .iter()
        .map(|tunnel| tunnel.name.len())
        .max()
        .unwrap_or(0);
    for tunnel in &tunnels {
        let servers: Vec<&str> = tunnel
            .peers
            .iter()
            .map(|peer| peer.endpoint.as_str())
            .collect();
        println!(
            "{:width$}  {:28}  {}",
            tunnel.name,
            servers.join(", "),
            how(tunnel, report.as_ref())
        );
    }
    Ok(())
}

fn status(name: Option<&str>) -> anyhow::Result<()> {
    let tunnels = thinkterm_wireguard::load_summary()?;
    let report = thinkterm_wireguard::read_live_report();
    let shown: Vec<&Summary> = match name {
        Some(name) => vec![tunnels
            .iter()
            .find(|tunnel| tunnel.name == name)
            .with_context(|| format!("there is no WireGuard tunnel named {name}"))?],
        None => tunnels.iter().collect(),
    };
    if shown.is_empty() {
        println!("No tunnels. `thinkterm wireguard import <file.conf>` keeps one.");
    }
    let now = unix_now();
    for (index, tunnel) in shown.iter().enumerate() {
        if index > 0 {
            println!();
        }
        println!("Tunnel:      {}", tunnel.name);
        println!("State:       {}", how(tunnel, report.as_ref()));
        println!("Public key:  {}", tunnel.public_key);
        println!("Addresses:   {}", tunnel.addresses.join(", "));
        let peers = report
            .as_ref()
            .and_then(|report| report.for_summary(tunnel))
            .map(|running| running.peers.clone())
            .unwrap_or_default();
        for (index, peer) in tunnel.peers.iter().enumerate() {
            println!("Server:      {}", peer.endpoint);
            println!("  Carries:   {}", peer.allowed_ips.join(", "));
            let Some(seen) = peers.get(index) else {
                continue;
            };
            if let Some(address) = &seen.address {
                println!("  At:        {address}");
            }
            match seen.last_handshake {
                Some(at) => {
                    let ago = now.saturating_sub(at);
                    let fresh = if ago < SESSION_LIFETIME_SECS {
                        ""
                    } else {
                        " (no session now)"
                    };
                    println!("  Handshake: {ago}s ago{fresh}");
                }
                None => println!("  Handshake: none yet"),
            }
            println!(
                "  Traffic:   {} received, {} sent",
                bytes(seen.rx_bytes),
                bytes(seen.tx_bytes)
            );
            if let Some(problem) = &seen.problem {
                println!("  Problem:   {problem}");
            }
        }
    }
    Ok(())
}

fn bytes(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.1} GiB", n as f64 / (1u64 << 30) as f64),
        n if n >= 1 << 20 => format!("{:.1} MiB", n as f64 / (1u64 << 20) as f64),
        n if n >= 1 << 10 => format!("{:.1} KiB", n as f64 / 1024.0),
        n => format!("{n} B"),
    }
}

/// `export`: the configuration, its secrets only when asked for, and then
/// never onto a terminal, where they would stay in its scrollback, a screen
/// share or a recording. A file it writes is new, and only its owner's.
fn export(name: &str, secrets: bool, output: Option<&std::path::Path>) -> anyhow::Result<()> {
    use std::io::IsTerminal;
    let config = settings::config_of(name)?;
    let text = match secrets {
        true => config.to_conf(),
        false => config.to_conf_without_secrets(),
    };
    match output {
        Some(path) => {
            write_secret_file(path, &text)?;
            println!("Wrote {name} to {}.", path.display());
        }
        None if secrets && std::io::stdout().is_terminal() => bail!(
            "the private key is not shown on the screen: write it to a file with \
             `--output FILE`, or send it into a pipe"
        ),
        None => print!("{text}"),
    }
    Ok(())
}

/// `genkey`: a new key pair, the private key kept off the screen as `export`
/// keeps it.
fn genkey(output: Option<&std::path::Path>) -> anyhow::Result<()> {
    use std::io::IsTerminal;
    let private = Key::generate();
    let public = public_key_of(&private);
    let text = format!("PrivateKey = {private}\nPublicKey  = {public}\n");
    match output {
        Some(path) => {
            write_secret_file(path, &text)?;
            println!(
                "Wrote the pair to {}.\nPublicKey  = {public}",
                path.display()
            );
        }
        None if std::io::stdout().is_terminal() => bail!(
            "the private key is not shown on the screen: write the pair to a file with \
             `--output FILE`, or send it into a pipe"
        ),
        None => print!("{text}"),
    }
    Ok(())
}

/// A new file at `path` holding `text`, keys and all, that only its owner reads: on Unix by
/// its mode, on Windows by an access list of its own that lets in this user alone, rather than
/// what it would take from its folder (`create_private_file`); and there it is made only inside
/// the user's own folder too. An existing file is never replaced.
fn write_secret_file(path: &std::path::Path, text: &str) -> anyhow::Result<()> {
    use std::io::Write;
    #[cfg(windows)]
    {
        let folder = path
            .parent()
            .filter(|folder| !folder.as_os_str().is_empty())
            .unwrap_or(std::path::Path::new("."));
        let home = config::HOME_DIR
            .canonicalize()
            .context("finding your user folder")?;
        let folder = folder
            .canonicalize()
            .with_context(|| format!("finding {}", folder.display()))?;
        if !inside(&folder, &home) {
            bail!(
                "on Windows a file takes the permissions of its folder, and {} may let other \
                 users in: write it inside your own folder, {}",
                folder.display(),
                home.display()
            );
        }
    }
    #[cfg(windows)]
    let mut file = create_private_file(path).with_context(|| {
        format!(
            "creating {} (an existing file is not replaced)",
            path.display()
        )
    })?;
    #[cfg(not(windows))]
    let mut file = {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options.open(path).with_context(|| {
            format!(
                "creating {} (an existing file is not replaced)",
                path.display()
            )
        })?
    };
    file.write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .with_context(|| format!("writing {}", path.display()))
}

/// A new file at `path`, never one there already, whose access list lets in the user running
/// this alone -- full access, and nothing taken from its folder ("D:P"), which a folder shared
/// with others would otherwise hand down to it.
#[cfg(windows)]
fn create_private_file(path: &std::path::Path) -> anyhow::Result<std::fs::File> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use std::ptr::null_mut;
    use winapi::shared::minwindef::{DWORD, FALSE};
    use winapi::shared::sddl::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use winapi::um::fileapi::{CreateFileW, CREATE_NEW};
    use winapi::um::handleapi::{CloseHandle, INVALID_HANDLE_VALUE};
    use winapi::um::minwinbase::SECURITY_ATTRIBUTES;
    use winapi::um::processthreadsapi::{GetCurrentProcess, OpenProcessToken};
    use winapi::um::securitybaseapi::GetTokenInformation;
    use winapi::um::winbase::LocalFree;
    use winapi::um::winnt::{
        TokenUser, FILE_ATTRIBUTE_NORMAL, GENERIC_WRITE, HANDLE, PSECURITY_DESCRIPTOR, TOKEN_QUERY,
        TOKEN_USER,
    };

    let last_error = || std::io::Error::last_os_error();
    // The user's SID, as text, from the process's token.
    let sid = unsafe {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == FALSE {
            return Err(last_error()).context("reading the process's token");
        }
        let mut len: DWORD = 0;
        GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len);
        // u64s, so that the TOKEN_USER read from it is aligned.
        let mut buffer = vec![0u64; (len as usize + 7) / 8 + 1];
        let read = GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * 8) as DWORD,
            &mut len,
        );
        let read_error = last_error();
        CloseHandle(token);
        if read == FALSE {
            return Err(read_error).context("reading the user from the process's token");
        }
        let user = &*(buffer.as_ptr() as *const TOKEN_USER);
        let mut text = null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut text) == FALSE {
            return Err(last_error()).context("writing out the user's SID");
        }
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        sid
    };
    let sddl: Vec<u16> = format!("D:P(A;;FA;;;{sid})")
        .encode_utf16()
        .chain(Some(0))
        .collect();
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1 as DWORD,
            &mut descriptor,
            null_mut(),
        ) == FALSE
        {
            return Err(last_error()).context("making the file's access list");
        }
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as DWORD,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: FALSE,
        };
        let handle = CreateFileW(
            wide.as_ptr(),
            GENERIC_WRITE,
            0,
            &mut attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            null_mut(),
        );
        let create_error = last_error();
        LocalFree(descriptor.cast());
        if handle == INVALID_HANDLE_VALUE {
            return Err(create_error.into());
        }
        Ok(std::fs::File::from_raw_handle(handle.cast()))
    }
}

/// Whether `folder` is `home` or inside it, both as the file system resolves them (links and
/// junctions followed, `..` gone).
#[cfg_attr(not(windows), allow(dead_code))]
fn inside(folder: &std::path::Path, home: &std::path::Path) -> bool {
    folder.starts_with(home)
}

/// Waits until the tunnel's servers have answered a handshake since the
/// switch `revision`, saying how it goes; fails after UP_WAIT, or sooner
/// when nothing takes the tunnel up, the tunnel left on either way. The
/// configuration switched on is `config_revision`'s.
fn wait_until_up(name: &str, revision: u64, config_revision: u64) -> anyhow::Result<()> {
    let start = Instant::now();
    let mut said = String::new();
    loop {
        let report =
            thinkterm_wireguard::read_live_report().filter(|report| report.revision >= revision);
        // Not up as far as anyone can tell: a failure to a script that
        // checks, as a server that does not answer is, the tunnel left on.
        if report.is_none() && start.elapsed() > Duration::from_secs(10) {
            bail!(
                "{name} is saved and on, but nothing has taken it up, so its server was not \
                 asked: it comes up once a mux server runs (`thinkterm-mux-server --daemonize`) \
                 and has started thinkterm-tailnet, whose log says why if it did not"
            );
        }
        if let Some(report) = report.as_ref() {
            // Acted on since the switch: turned off since, or imported
            // anew, it is not this one to wait for.
            let Some(tunnel) = report
                .tunnel(name)
                .filter(|tunnel| tunnel.config_revision == config_revision)
            else {
                bail!("the requested configuration of WireGuard tunnel {name} has changed");
            };
            if tunnel.state == TunnelState::Running
                && !tunnel.peers.is_empty()
                && tunnel.peers.iter().all(|peer| peer.answered())
            {
                println!("{name} is up: its server answered.");
                return Ok(());
            }
            let summary = thinkterm_wireguard::load_summary()?
                .into_iter()
                .find(|tunnel| tunnel.name == name);
            if let Some(summary) = summary {
                let now = how(&summary, Some(report));
                if now != said {
                    println!("{name}: {now}");
                    said = now;
                }
            }
        }
        if start.elapsed() > UP_WAIT {
            bail!(
                "{name} is on, but its server has not answered in {}s: the server has to be \
                 reachable over UDP at its Endpoint and know this tunnel's public key \
                 (`thinkterm wireguard status {name}`)",
                UP_WAIT.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_file_is_new_and_its_owners_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("home.conf");
        write_secret_file(&path, "PrivateKey = x\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "PrivateKey = x\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        // Never over a file there.
        let err = format!("{:#}", write_secret_file(&path, "other").unwrap_err());
        assert!(err.contains("not replaced"), "{}", err);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "PrivateKey = x\n");
    }

    #[test]
    fn only_the_users_own_folder_is_inside_it() {
        use std::path::Path;
        let home = Path::new("/Users/dev");
        assert!(inside(Path::new("/Users/dev"), home));
        assert!(inside(Path::new("/Users/dev/Documents/vpn"), home));
        assert!(!inside(Path::new("/Users/Public"), home));
        assert!(
            !inside(Path::new("/Users/developer"), home),
            "a component, not a prefix"
        );
        assert!(!inside(Path::new("/VPN"), home));
    }

    #[test]
    fn sizes_read_as_people_read_them() {
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(1536), "1.5 KiB");
        assert_eq!(bytes(3 << 20), "3.0 MiB");
    }
}
