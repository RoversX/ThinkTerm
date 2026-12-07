//! ThinkTerm: IdentitiesOnly with a key that lives in the agent.

use crate::sshd::*;
use std::process::Command;
use std::time::{Duration, Instant};
use wezterm_ssh::{Config, Session, SessionEvent};

/// The variable the child run of this test program is given the session's
/// configuration in, a `name=value` a line.
const CHILD_CONFIG: &str = "THINKTERM_TEST_SSH2_CONFIG";

/// With IdentitiesOnly, the ssh2 backend signs in with an agent key that a
/// listed IdentityFile holds, as ssh does. The file listed here is the
/// key's public half alone, so only the agent can sign. ssh2 finds its
/// agent through SSH_AUTH_SOCK and nothing else, so the session is made in
/// a child run of this program, with that set for it alone.
#[rstest::rstest]
#[case::lower_case("yes")]
#[case::capitalised("Yes")]
#[cfg_attr(not(all(unix, feature = "ssh2")), ignore)]
fn ssh2_signs_in_with_an_agent_key_a_listed_file_holds(#[case] identities_only: &str) {
    if !sshd_available() {
        return;
    }
    let sshd = Sshd::spawn(Default::default()).unwrap();
    let key = sshd.tmp.path().join("id_rsa");
    let added = Command::new("ssh-add")
        .arg(&key)
        .env("SSH_AUTH_SOCK", sshd.agent_sock())
        .output()
        .unwrap();
    assert!(
        added.status.success(),
        "ssh-add: {}",
        String::from_utf8_lossy(&added.stderr)
    );
    // The public half alone: no private key goes with it.
    let listed = sshd.tmp.path().join("listed");
    std::fs::copy(key.with_extension("pub"), listed.with_extension("pub")).unwrap();

    let mut config = sshd.client_config(&Config::new());
    // ThinkTerm makes a known_hosts file only in a `.ssh` folder: this one
    // is made here, empty.
    std::fs::write(&config["userknownhostsfile"], "").unwrap();
    config.insert("wezterm_ssh_backend".into(), "ssh2".into());
    config.insert("identityfile".into(), listed.display().to_string());
    config.insert("identitiesonly".into(), identities_only.into());
    let lines: String = config.iter().map(|(k, v)| format!("{k}={v}\n")).collect();

    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "e2e::identities_only::ssh2_child",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_CONFIG, lines)
        .env("SSH_AUTH_SOCK", sshd.agent_sock())
        // To files, which never fill up as a pipe nobody reads yet would.
        .stdout(std::fs::File::create(sshd.tmp.path().join("child.out")).unwrap())
        .stderr(std::fs::File::create(sshd.tmp.path().join("child.err")).unwrap())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let stdout = std::fs::read_to_string(sshd.tmp.path().join("child.out")).unwrap_or_default();
    let stderr = std::fs::read_to_string(sshd.tmp.path().join("child.err")).unwrap_or_default();
    assert!(
        status.is_some_and(|status| status.success())
            && stdout.contains("signed in through the agent"),
        "{:?}\n{}\n{}",
        status,
        stdout,
        stderr
    );
}

/// The session of [`ssh2_signs_in_with_an_agent_key_a_listed_file_holds`],
/// run in a child of the test program; run by itself, it does nothing.
#[test]
#[ignore]
fn ssh2_child() {
    let Ok(lines) = std::env::var(CHILD_CONFIG) else {
        return;
    };
    let config: wezterm_ssh::ConfigMap = lines
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    smol::block_on(async {
        let (_session, events) = Session::connect(config).unwrap();
        while let Ok(event) = events.recv().await {
            match event {
                SessionEvent::HostVerify(verify) => verify.answer(true).await.unwrap(),
                // Only the agent can sign in: any prompt means it did not.
                SessionEvent::Authenticate(auth) => auth.answer(vec![]).await.unwrap(),
                SessionEvent::Authenticated => {
                    println!("signed in through the agent");
                    return;
                }
                SessionEvent::Error(err) | SessionEvent::AuthenticationRefused(err) => {
                    panic!("{}", err)
                }
                SessionEvent::HostVerificationFailed(failed) => panic!("{}", failed),
                SessionEvent::Banner(_) => {}
            }
        }
        panic!("the session ended before signing in");
    })
}
