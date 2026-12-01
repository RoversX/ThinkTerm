//! A WireGuard tunnel held by `thinkterm-tailnet`, end to end: the tunnel
//! saved in the settings, the program bringing it up as the mux server
//! runs it, and a connection asked of it the way an SSH session asks,
//! carried to the kernel's own WireGuard and back. All of it in a user and
//! network namespace of the test's own and a home of its own: nothing of
//! the machine's network, settings or running ThinkTerm is touched.
//!
//! Skipped, saying so, where the namespace cannot be had or the kernel has
//! no WireGuard (see thinkterm-wireguard's tests/kernel.rs).

#![cfg(target_os = "linux")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use thinkterm_wireguard::config::{public_key_of, Key};
use thinkterm_wireguard::TunnelState;

#[path = "../../thinkterm-wireguard/tests/support/wgnl.rs"]
mod wgnl;

const PROGRAM: &str = env!("CARGO_BIN_EXE_thinkterm-tailnet");

fn in_own_namespace(name: &str) -> bool {
    if std::env::var_os("THINKTERM_WG_NETNS").is_some() {
        return true;
    }
    let can = Command::new("unshare")
        .args(["-U", "-r", "-n", "true"])
        .status()
        .is_ok_and(|status| status.success());
    if !can {
        eprintln!("skipped: no user and network namespace of its own here");
        return false;
    }
    let status = Command::new("unshare")
        .args(["-U", "-r", "-n", "--"])
        .arg(std::env::current_exe().unwrap())
        .args([name, "--exact", "--nocapture", "--test-threads=1"])
        .env("THINKTERM_WG_NETNS", "1")
        .status()
        .expect("running the test in its namespace");
    assert!(status.success(), "{name} failed in its namespace");
    false
}

fn ip(args: &str) -> bool {
    Command::new("ip")
        .args(args.split_whitespace())
        .status()
        .is_ok_and(|status| status.success())
}

fn wait_for<T>(what: &str, wait: Duration, mut found: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + wait;
    loop {
        if let Some(found) = found() {
            return found;
        }
        assert!(Instant::now() < deadline, "{what} within {wait:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

struct Program(Child);

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start_program(home: &Path) -> Program {
    Program(
        Command::new(PROGRAM)
            .arg("--parent")
            .arg(std::process::id().to_string())
            .env("HOME", home)
            .env_remove("XDG_RUNTIME_DIR")
            .env_remove("XDG_DATA_HOME")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

#[test]
fn holder_retries_its_listener_and_applies_the_selected_revision() {
    use thinkterm_wireguard::settings;
    const NAME: &str = "holder_retries_its_listener_and_applies_the_selected_revision";
    // HOME and the runtime paths are process-wide. Give this test and its holder
    // a private home without changing the environment of concurrent tests.
    if std::env::var_os("THINKTERM_WG_HOLDER_TEST").is_none() {
        let home = tempfile::Builder::new()
            .prefix("ttw-")
            .tempdir_in("/tmp")
            .unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args([NAME, "--exact", "--nocapture"])
            .env("HOME", home.path())
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_RUNTIME_DIR")
            .env("THINKTERM_WG_HOLDER_TEST", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    let endpoint = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let key = Key::generate();
    let conf = format!(
        "[Interface]\nPrivateKey = {key}\nAddress = 10.77.0.2/32\n\n[Peer]\nPublicKey = {}\n\
         Endpoint = {}\nAllowedIPs = 10.77.0.0/24\n",
        public_key_of(&Key::generate()),
        endpoint.local_addr().unwrap()
    );
    let original = settings::import("lab", &conf, true, false).unwrap().summary;
    let mut equivalent = key;
    equivalent.0[0] ^= 1;
    assert_eq!(public_key_of(&key), public_key_of(&equivalent));
    let duplicate = conf.replace(&key.to_string(), &equivalent.to_string());
    let error = settings::import("another", &duplicate, true, false)
        .err()
        .unwrap();
    assert!(error.to_string().contains("same public key"));

    let socket = home.join(".local/share/ThinkTerm/wireguard.sock");
    std::fs::create_dir(&socket).unwrap();
    let program = start_program(&home);
    let wait = Duration::from_secs(10);
    wait_for("the failed bind", wait, || {
        let report = thinkterm_wireguard::read_live_report()?;
        matches!(&report.for_summary(&original)?.state, TunnelState::Failed { error }
            if error.contains("opening the WireGuard holder socket"))
        .then_some(())
    });
    std::fs::remove_dir(socket).unwrap();
    wait_for("a working listener in the same process", wait, || {
        let report = thinkterm_wireguard::read_live_report()?;
        (report.for_summary(&original)?.state == TunnelState::Running).then_some(())
    });

    let replacement = conf.replace("10.77.0.0/24", "10.78.0.0/24");
    let current = settings::import("lab", &replacement, true, true)
        .unwrap()
        .summary;
    assert!(current.revision > original.revision);
    let error = thinkterm_wireguard::dial(
        "lab",
        None,
        "10.77.0.1",
        22,
        wezterm_ssh::AddressFamily::Any,
        Some(wait),
        &|| false,
        false,
    )
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("no server of the tunnel carries"),
        "{error:#}"
    );
    let (up, config_revision) = settings::bring_up("lab").unwrap();
    // A switch is not a new configuration: what connects through the one
    // shown still does.
    assert_eq!(config_revision, current.config_revision);
    wait_for("the holder to act on a second up", wait, || {
        let report = thinkterm_wireguard::read_live_report()?;
        (report.for_summary(&original).is_none()
            && report.for_summary(&current).is_some()
            && report.tunnel("lab")?.revision == up)
            .then_some(())
    });

    let report = config::RUNTIME_DIR.join(config::runtime_file_name("wireguard-status.json"));
    let persisted = std::fs::read_to_string(&report).unwrap();
    let holder = format!("\"pid\": {},", program.0.id());
    assert!(persisted.contains(&holder));
    drop(program);
    // A reused, live PID cannot make an orphaned running report current.
    let reused = format!("\"pid\": {},", std::process::id());
    std::fs::write(&report, persisted.replace(&holder, &reused)).unwrap();
    assert!(thinkterm_wireguard::read_live_report().is_none());
    assert!(settings::config_of("lab")
        .unwrap()
        .to_conf()
        .contains("10.78.0.0/24"));
}

#[test]
fn a_saved_tunnel_carries_a_connection_asked_of_the_program() {
    if !in_own_namespace("a_saved_tunnel_carries_a_connection_asked_of_the_program") {
        return;
    }
    // This process reads and writes the settings in the same home.
    let home = tempfile::Builder::new()
        .prefix("ttw-")
        .tempdir_in("/tmp")
        .unwrap();
    std::env::set_var("HOME", home.path());
    std::env::remove_var("XDG_RUNTIME_DIR");
    std::env::remove_var("XDG_DATA_HOME");

    assert!(ip("link set lo up"));
    if !ip("link add wg0 type wireguard") {
        eprintln!("skipped: the kernel has no WireGuard");
        return;
    }
    let client = Key::generate();
    let server = Key::generate();
    wgnl::set_device(
        "wg0",
        &server.0,
        51820,
        &public_key_of(&client).0,
        None,
        &[("10.77.0.2".parse().unwrap(), 32)],
    )
    .unwrap();
    assert!(ip("addr add 10.77.0.1/24 dev wg0"));
    assert!(ip("link set wg0 up"));
    let listener = TcpListener::bind("10.77.0.1:7000").unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = stream.read(&mut buf) {
                    if n == 0 || stream.write_all(&buf[..n]).is_err() {
                        return;
                    }
                }
            });
        }
    });

    let conf = format!(
        "[Interface]\nPrivateKey = {client}\nAddress = 10.77.0.2/32\nDNS = 10.77.0.1\n\n\
         [Peer]\nPublicKey = {}\nEndpoint = 127.0.0.1:51820\nAllowedIPs = 10.77.0.0/24\n",
        public_key_of(&server)
    );
    let imported = thinkterm_wireguard::settings::import("lab", &conf, true, false).unwrap();
    assert_eq!(imported.ignored.len(), 1, "{:?}", imported.ignored);
    assert!(thinkterm_wireguard::wanted());
    let mut program = start_program(home.path());

    // Up, and its server answered, as the report says.
    wait_for("a report of the tunnel up", Duration::from_secs(10), || {
        let report = thinkterm_wireguard::read_live_report()?;
        let tunnel = report.tunnel("lab")?;
        (tunnel.state == TunnelState::Running && tunnel.peers[0].last_handshake.is_some())
            .then_some(())
    });

    let dial = |host: &str| {
        thinkterm_wireguard::dial(
            "lab",
            None,
            host,
            7000,
            wezterm_ssh::AddressFamily::Any,
            Some(Duration::from_secs(10)),
            &|| false,
            false,
        )
    };
    let socket = dial("10.77.0.1").expect("a connection through the tunnel");
    let mut stream = std::net::TcpStream::from(socket);
    stream.write_all(b"ping").unwrap();
    let mut back = [0u8; 4];
    stream.read_exact(&mut back).unwrap();
    assert_eq!(&back, b"ping");
    drop(stream);

    // A tunnel turned on just now: its first connection waits for it to
    // come up, rather than be told it is not running. (Its server does
    // not know this key, so it gets no further than that.)
    let other = Key::generate();
    let other_conf = conf.replace(&client.to_string(), &other.to_string());
    thinkterm_wireguard::settings::import("lab2", &other_conf, true, false).unwrap();
    let early = thinkterm_wireguard::dial(
        "lab2",
        None,
        "10.77.0.1",
        7000,
        wezterm_ssh::AddressFamily::Any,
        Some(Duration::from_secs(4)),
        &|| false,
        false,
    )
    .unwrap_err();
    assert!(!format!("{early:#}").contains("not running"), "{early:#}");
    thinkterm_wireguard::settings::remove("lab2").unwrap();

    // What it cannot reach, it says why, and goes nowhere else.
    let outside = format!("{:#}", dial("192.0.2.1").unwrap_err());
    assert!(
        outside.contains("no server of the tunnel carries"),
        "{outside}"
    );
    let unknown = thinkterm_wireguard::dial(
        "elsewhere",
        None,
        "10.77.0.1",
        7000,
        wezterm_ssh::AddressFamily::Any,
        None,
        &|| false,
        false,
    )
    .unwrap_err();
    assert!(format!("{unknown:#}").contains("no WireGuard tunnel named elsewhere"));
    // A connection set up for another configuration of the tunnel -- since
    // set up again under its name -- is refused, not carried.
    let stale = thinkterm_wireguard::dial(
        "lab",
        Some(u64::MAX),
        "10.77.0.1",
        7000,
        wezterm_ssh::AddressFamily::Any,
        None,
        &|| false,
        false,
    )
    .unwrap_err();
    assert!(format!("{stale:#}").contains("set up again"), "{stale:#}");

    // A session open as the tunnel is turned off ends with it, another
    // tunnel left on: the tunnel does not keep running for it.
    let another = conf.replace(&client.to_string(), &Key::generate().to_string());
    thinkterm_wireguard::settings::import("lab3", &another, true, false).unwrap();
    let mut open = std::net::TcpStream::from(dial("10.77.0.1").expect("a connection"));
    open.write_all(b"ping").unwrap();
    open.read_exact(&mut back).unwrap();
    thinkterm_wireguard::settings::set_enabled("lab", false).unwrap();
    open.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let ended = open.read(&mut back);
    assert!(
        matches!(&ended, Ok(0))
            || ended.as_ref().is_err_and(|err| !matches!(
                err.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            )),
        "the session outlived its tunnel: {ended:?}"
    );
    assert!(
        program.0.try_wait().unwrap().is_none(),
        "the program ended with a tunnel on"
    );

    // Off, it goes, and with the tailnet off the program ends.
    thinkterm_wireguard::settings::remove("lab3").unwrap();
    assert!(!thinkterm_wireguard::wanted());
    let off = format!("{:#}", dial("10.77.0.1").unwrap_err());
    assert!(off.contains("is off"), "{off}");
    let ended = wait_for("the program to end", Duration::from_secs(10), || {
        program.0.try_wait().unwrap()
    });
    assert!(ended.success(), "{ended}");
}

#[test]
fn tunnels_held_by_a_program_on_its_way_out_are_taken_up_once_it_has_gone() {
    if !in_own_namespace("tunnels_held_by_a_program_on_its_way_out_are_taken_up_once_it_has_gone") {
        return;
    }
    let home = tempfile::Builder::new()
        .prefix("ttw-")
        .tempdir_in("/tmp")
        .unwrap();
    std::env::set_var("HOME", home.path());
    std::env::remove_var("XDG_RUNTIME_DIR");
    std::env::remove_var("XDG_DATA_HOME");
    assert!(ip("link set lo up"));
    let conf = format!(
        "[Interface]\nPrivateKey = {}\nAddress = 10.77.0.2/32\n\n[Peer]\nPublicKey = {}\n\
         Endpoint = 127.0.0.1:51820\nAllowedIPs = 10.77.0.0/24\n",
        Key::generate(),
        public_key_of(&Key::generate())
    );
    thinkterm_wireguard::settings::import("lab", &conf, true, false).unwrap();
    // The predecessor's program, as it holds them during a takeover.
    let dir = home.path().join(".local/share/ThinkTerm");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("wireguard-tunnels.lock"))
        .unwrap();
    lock.try_lock().unwrap();
    let _program = start_program(home.path());
    wait_for(
        "a report of the tunnels held elsewhere",
        Duration::from_secs(10),
        || {
            let report = thinkterm_wireguard::read_live_report()?;
            (report.tunnel("lab")?.state == TunnelState::HeldElsewhere).then_some(())
        },
    );
    drop(lock);
    wait_for(
        "the tunnel up once let go of",
        Duration::from_secs(10),
        || {
            let report = thinkterm_wireguard::read_live_report()?;
            (report.tunnel("lab")?.state == TunnelState::Running).then_some(())
        },
    );
}
